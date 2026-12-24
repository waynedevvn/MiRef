// GIF and video playback for IMAGE nodes with media 1 / 2 and the "playing" flag. Ported from the rules of
// the earlier media-pool implementation: largest on screen plays first, per-kind caps (spec section 8: 1 video / 6 GIFs on a
// phone, 2 / 12 on desktop), players kept a few seconds after they stop, frames composed at the size shown.
// GIF and animated WebP: `ImageDecoder` (WebCodecs) with the file's real MIME where present, else (Safari) through the
// decode worker (`webp-anim.ts`).
// Video: one `<video playsinline muted loop>` per playing item from a blob URL, once the whole file is here.
// A video that does not play shows a poster: its first frame, grabbed once.
import { CanvasSource, ImageSource, Texture, VideoSource, type Renderer } from 'pixi.js';
import { newDecodeWorker, type AssetSource } from './textures';
import { Refresh } from './beat';
import { animDelays, animType, steadyDelay, webpFrames, type ImageDecoderLike } from './webp-anim';

export interface MediaLimits {
  videos: number; gifs: number; minPlayPx: number; keepMs: number; posters: number; gifMinSide: number;
  /** Longest poster side, device pixels (posters are first frames, not full-size textures). */
  posterSide: number;
}

export const mediaLimits = (phone: boolean): MediaLimits => ({
  videos: phone ? 1 : 2,
  gifs: phone ? 6 : 12,
  minPlayPx: 48,
  keepMs: 5000,
  posters: phone ? 8 : 16,
  gifMinSide: 128,
  posterSide: phone ? 1024 : 2048,
});

/** Playback the core asked for (`ShellEffect` media), kept per asset so a restarted player gets it again. */
export interface MediaControl {
  id: string;
  playing: boolean;
  loop: boolean;
  muted: boolean;
  volume: number;
  speed: number;
  /** Seek target not yet applied (seconds, or a GIF frame index). */
  seek: number | null;
}

/** `App.mediaProgress`: playback position for the Player panel. */
export type MediaReport = (id: string, playing: boolean, time: number, duration: number) => void;

/** Poster size: the side shown, never above the cap, aspect kept. */
export function posterSize(w: number, h: number, want: number, cap: number): [number, number] {
  const side = Math.max(1, Math.min(cap, Math.ceil(want) || cap));
  const r = Math.min(1, side / Math.max(1, w, h));
  return [Math.max(1, Math.round(w * r)), Math.max(1, Math.round(h * r))];
}

/** Milliseconds a frame stays, from its `duration` in microseconds. A delay of 0 or 10 ms plays as 100 ms, as in browsers. */
export function frameDelay(duration: number | null | undefined): number {
  const ms = (duration ?? 100_000) / 1000;
  return ms > 10 ? ms : 100;
}

/** When the next frame is due. The schedule is the file's own: a late timer is made up for, a real stall starts it over. */
export function nextDue(due: number, step: number, now: number): number {
  return now < due + step ? due + step : now + step;
}

/** Position reports per playing item: enough for the Player panel, each one redraws panels. */
const REPORT_MS = 250;

export interface MediaCandidate {
  asset: string;
  kind: 'gif' | 'video';
  /** Shorter on-screen side, CSS pixels. */
  side: number;
  /** Longest side wanted for frames, device pixels. */
  want: number;
  area: number;
  /** IMAGE flag bit 2. */
  playing: boolean;
}

/** Which candidates play: asked to play, big enough, largest first, within the per-kind caps. */
export function choosePlaying(cands: MediaCandidate[], limits: MediaLimits): Set<string> {
  const out = new Set<string>();
  let videos = 0, gifs = 0;
  const ordered = cands.filter((c) => c.playing && c.side >= limits.minPlayPx)
    .sort((a, b) => b.area - a.area || (a.asset < b.asset ? -1 : a.asset > b.asset ? 1 : 0));
  for (const c of ordered) {
    if (out.has(c.asset)) continue;
    if (c.kind === 'video' && videos < limits.videos) { videos++; out.add(c.asset); }
    else if (c.kind === 'gif' && gifs < limits.gifs) { gifs++; out.add(c.asset); }
  }
  return out;
}

/** GIF frame size for what is shown: a power of two, kept until it is clearly wrong (Studio's gifSide). */
export function gifSide(shown: number, current: number, limits: MediaLimits) {
  const wanted = Math.max(limits.gifMinSide, 2 ** Math.ceil(Math.log2(Math.max(1, shown))));
  return current && wanted < current && wanted * 2 >= current ? current : wanted;
}

interface Player {
  asset: string;
  kind: 'gif' | 'video';
  texture?: Texture;
  lastSeen: number;
  /** Advancing now (not paused by the core). */
  running: boolean;
  stop(): void;
  resize?(side: number): void;
  control?(c: MediaControl): void;
}

/** The newest pool: the shell effect runner asks it for frame PNGs (`ExtractMediaFrame`). */
let activeMediaPool: MediaPool | null = null;

/** Extract the current frame of `id` (blob `asset`) from the live media pool; null when there is none. */
export function extractMediaFrame(id: string, asset: string): Promise<Blob | null> {
  return activeMediaPool ? activeMediaPool.extractFrame(id, asset) : Promise.resolve(null);
}

interface Poster { texture?: Texture; lastSeen: number; loading: boolean; bytes: number }

export class MediaPool {
  private players = new Map<string, Player>();
  private posters = new Map<string, Poster>();
  private posterLoads = 0;
  private controls = new Map<string, MediaControl>();
  private lastUpdate = -1;
  private dead = false;

  constructor(
    private renderer: Renderer,
    private source: AssetSource,
    private onChange: () => void,
    public limits: MediaLimits,
    private report: MediaReport = () => {},
  ) {
    activeMediaPool = this;
  }

  setRenderer(renderer: Renderer) { this.renderer = renderer; }

  /** The display's refreshes, shared by every playing GIF. */
  private refresh = new Refresh();
  /** Last position (seconds, or a GIF frame index) each item reported: the frame `extractFrame` reads. */
  private positions = new Map<string, number>();

  private progress(id: string, playing: boolean, time: number, duration: number) {
    this.positions.set(id, time);
    this.report(id, playing, time, duration);
  }

  /**
   * The current frame of a GIF, animated WebP or video item as a full-size PNG (`#34`), or null. A paused or
   * off-screen item has no live player, so the frame is decoded again from the stored original.
   */
  async extractFrame(id: string, asset: string): Promise<Blob | null> {
    const blob = await this.source.blob(asset);
    if (!blob) return null;
    const at = this.positions.get(id) ?? 0;
    const canvas = document.createElement('canvas');
    const toPng = () => new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, 'image/png'));
    if (blob.type.startsWith('video/')) {
      const video = document.createElement('video');
      const url = URL.createObjectURL(blob);
      try {
        video.muted = true; video.playsInline = true; video.preload = 'auto'; video.src = url;
        await new Promise<void>((resolve, reject) => {
          video.onloadeddata = () => {
            const target = Math.max(0, Math.min(at, video.duration || at));
            if (Math.abs(video.currentTime - target) < 1e-4) resolve();
            else video.currentTime = target;
          };
          video.onseeked = () => resolve();
          video.onerror = () => reject(new Error('video'));
        });
        canvas.width = video.videoWidth; canvas.height = video.videoHeight;
        canvas.getContext('2d')!.drawImage(video, 0, 0);
        return await toPng();
      } catch { return null; } finally {
        video.removeAttribute('src');
        URL.revokeObjectURL(url);
      }
    }
    const Decoder = (globalThis as { ImageDecoder?: new (o: { data: ArrayBuffer; type: string }) => ImageDecoderLike }).ImageDecoder;
    const type = animType(new Uint8Array(await blob.slice(0, 16).arrayBuffer()), blob.type);
    let dec: ImageDecoderLike | null = null;
    try {
      if (Decoder) dec = new Decoder({ data: await blob.arrayBuffer(), type });
      else if (type === 'image/webp') dec = webpFrames(blob, newDecodeWorker);
      if (!dec) return null;
      await dec.tracks.ready;
      const count = dec.tracks.selectedTrack?.frameCount ?? 1;
      const { image } = await dec.decode({ frameIndex: Math.max(0, Math.min(count - 1, Math.round(at))) });
      canvas.width = image.displayWidth; canvas.height = image.displayHeight;
      canvas.getContext('2d')!.drawImage(image.source ?? (image as unknown as CanvasImageSource), 0, 0);
      image.close();
      return await toPng();
    } catch { return null; } finally { dec?.close(); }
  }

  /** Starts and stops players for what is on screen now. */
  update(cands: MediaCandidate[], now = performance.now()) {
    const play = choosePlaying(cands, this.limits);
    const byAsset = new Map(cands.map((c) => [c.asset, c]));
    this.lastUpdate = now;
    for (const asset of play) {
      const c = byAsset.get(asset)!;
      let p = this.players.get(asset);
      if (!p) {
        const made = c.kind === 'gif' ? this.gif(c) : this.video(c);
        if (made) {
          this.players.set(asset, (p = made));
          const ctl = this.controls.get(asset);
          if (ctl) made.control?.(ctl);
        }
      }
      if (p) { p.lastSeen = now; p.resize?.(c.want); }
    }
    for (const [asset, p] of this.players) {
      if (!play.has(asset) && now - p.lastSeen >= this.limits.keepMs) { p.stop(); this.players.delete(asset); }
    }
    // Posters for videos that do not play, largest first.
    const wanted = cands.filter((c) => c.kind === 'video' && !play.has(c.asset)).sort((a, b) => b.area - a.area)
      .slice(0, this.limits.posters);
    for (const c of wanted) {
      const p = this.posters.get(c.asset);
      if (p) p.lastSeen = now;
      else if (this.posterLoads < 2) this.loadPoster(c.asset, c.want, now);
    }
    if (this.posters.size > this.limits.posters * 2) {
      const old = [...this.posters].filter(([a]) => !wanted.some((c) => c.asset === a)).sort((a, b) => a[1].lastSeen - b[1].lastSeen);
      for (const [a, p] of old.slice(0, this.posters.size - this.limits.posters * 2)) { p.texture?.destroy(true); this.posters.delete(a); }
    }
  }

  /** Live texture of a playing item, or its poster (videos), or undefined (the still image path draws it). */
  texture(asset: string): Texture | undefined {
    const p = this.players.get(asset);
    if (p?.texture && !p.texture.destroyed) return p.texture;
    const poster = this.posters.get(asset)?.texture;
    return poster && !poster.destroyed ? poster : undefined;
  }

  /**
   * A video on screen advances: the player keeps drawing frames. GIFs ask for their own frames (onChange) and
   * players kept for a while off screen or paused by the core need none.
   */
  playing() {
    for (const p of this.players.values()) {
      if (p.kind === 'video' && p.texture && p.running && p.lastSeen === this.lastUpdate) return true;
    }
    return false;
  }

  counts() {
    let videos = 0, gifs = 0;
    for (const p of this.players.values()) if (p.kind === 'video') videos++; else gifs++;
    return { videos, gifs, posters: this.posters.size };
  }

  /** GPU bytes of posters and live frames (they count against the texture budget, spec 8). */
  bytes() {
    let n = 0;
    for (const p of this.posters.values()) n += p.bytes;
    for (const p of this.players.values()) {
      const src = p.texture?.source;
      if (src && !p.texture!.destroyed) n += src.pixelWidth * src.pixelHeight * 4;
    }
    return n;
  }

  /** `ShellEffect` media: play, pause, seek, loop, mute, volume, speed for the item's asset. */
  control(asset: string, c: Omit<MediaControl, 'seek'> & { seek: number | null }) {
    const prev = this.controls.get(asset);
    const next: MediaControl = { ...c, seek: c.seek ?? (prev && prev.id === c.id ? prev.seek : null) };
    this.controls.set(asset, next);
    if (c.seek != null && Number.isFinite(c.seek)) this.positions.set(c.id, c.seek);
    this.players.get(asset)?.control?.(next);
    this.onChange();
  }

  /** The original of `asset` is stored now: entries that started before it came (and got nothing) start again. */
  blobReady(asset: string) {
    const p = this.players.get(asset);
    if (p && !p.texture) { p.stop(); this.players.delete(asset); }
    const poster = this.posters.get(asset);
    if (poster && !poster.texture && !poster.loading) this.posters.delete(asset);
  }

  /** Drops `p` when it ended without a texture (no blob yet, decode failed), so a later frame retries it. */
  private failed(p: Player) {
    if (this.players.get(p.asset) === p) this.players.delete(p.asset);
    p.stop();
  }

  /** Assets whose animation this browser cannot play (a GIF without `ImageDecoder`): their still stays. */
  private stills = new Set<string>();

  private gif(c: MediaCandidate): Player | null {
    const Decoder = (globalThis as { ImageDecoder?: new (o: { data: ArrayBuffer; type: string }) => ImageDecoderLike }).ImageDecoder;
    if (this.stills.has(c.asset)) return null;
    const player: Player = { asset: c.asset, kind: 'gif', lastSeen: performance.now(), running: true, stop: () => { stopped = true; } };
    let stopped = false;
    // Set from player.control (a closure): typed this way so the frame loop below is not narrowed to null.
    let ctl = null as MediaControl | null;
    let wake = null as (() => void) | null;
    let side = gifSide(c.want, 0, this.limits);
    const canvas = document.createElement('canvas');
    const ctx = canvas.getContext('2d')!;
    let source: CanvasSource | undefined;
    player.resize = (want) => { side = gifSide(want, side, this.limits); };
    player.control = (next) => {
      ctl = next;
      player.running = next.playing;
      const w = wake; wake = null; w?.(); // a paused loop looks again (play, or a seek shows one frame)
    };
    player.stop = () => {
      stopped = true;
      const w = wake; wake = null; w?.();
      player.texture?.destroy(true);
      player.texture = undefined;
    };
    void (async () => {
      const blob = await this.source.blob(c.asset);
      if (!blob || stopped || this.dead) { this.failed(player); return; }
      let dec: ImageDecoderLike;
      let steady: number | null = null;
      try {
        // The file's real type from its header (animated WebP as well as GIF), not the stored label.
        const type = animType(new Uint8Array(await blob.slice(0, 16).arrayBuffer()), blob.type);
        const data = await blob.arrayBuffer();
        steady = steadyDelay(animDelays(new Uint8Array(data)));
        if (Decoder) dec = new Decoder({ data, type });
        else dec = webpFrames(blob, newDecodeWorker);
        await dec.tracks.ready;
      } catch {
        if (!Decoder) this.stills.add(c.asset); // no animation after all, or a broken file: its still stays
        this.failed(player);
        return;
      }
      const count = dec.tracks.selectedTrack?.frameCount ?? 1;
      if (count < 2) { dec.close(); this.failed(player); return; }
      let index = 0;
      let due = 0;
      let refreshed = 0; // the refresh this frame was given to
      let reported = 0;
      let wasRunning: boolean | null = null;
      // The next frame decodes while this one shows, so its decode time does not add to the delay.
      let ahead: { index: number; frame: ReturnType<ImageDecoderLike['decode']> } | null = null;
      const drop = () => { ahead?.frame.then(({ image }) => image.close(), () => {}); ahead = null; };
      try {
        while (!stopped && !this.dead) {
          const seeking = ctl?.seek != null;
          if (ctl?.seek != null) { index = Math.max(0, Math.min(count - 1, Math.round(ctl.seek))); ctl.seek = null; }
          const ready = ahead as { index: number; frame: ReturnType<ImageDecoderLike['decode']> } | null;
          if (ready && ready.index !== index) drop();
          const frame = ready && ready.index === index ? ready.frame : dec.decode({ frameIndex: index });
          ahead = null;
          const { image } = await frame;
          const shown = performance.now();
          if (seeking || due === 0) { due = shown; refreshed = 0; }
          const w = image.displayWidth, h = image.displayHeight;
          const ratio = Math.min(1, side / Math.max(w, h));
          const cw = Math.max(1, Math.round(w * ratio)), chh = Math.max(1, Math.round(h * ratio));
          if (canvas.width !== cw || canvas.height !== chh) {
            canvas.width = cw; canvas.height = chh;
            player.texture?.destroy(true);
            player.texture = undefined;
          }
          ctx.clearRect(0, 0, cw, chh);
          ctx.drawImage(image.source ?? (image as unknown as CanvasImageSource), 0, 0, cw, chh);
          const delay = steady ?? frameDelay(image.duration);
          image.close();
          if (stopped) break;
          if (!player.texture) {
            source = new CanvasSource({ resource: canvas, alphaMode: 'premultiply-alpha-on-upload' });
            player.texture = new Texture({ source });
          } else source?.update();
          this.onChange();
          if (ctl && (seeking || !ctl.playing || wasRunning !== player.running || shown - reported >= REPORT_MS)) {
            reported = shown;
            wasRunning = player.running;
            this.progress(ctl.id, player.running, index, count);
          }
          const speed = ctl?.speed && ctl.speed > 0 ? ctl.speed : 1;
          const step = delay / speed;
          due = nextDue(refreshed && this.refresh.whole(step) ? refreshed : due, step, performance.now());
          if (!ctl || ctl.playing) {
            const next = (index + 1) % count;
            ahead = { index: next, frame: dec.decode({ frameIndex: next }) };
            ahead.frame.catch(() => {}); // reported when it is awaited
          }
          refreshed = await this.refresh.near(due);
          // Paused by the core: wait for play (or a seek, which shows one frame) or stop.
          if (ctl && !ctl.playing) due = 0;
          while (ctl && !ctl.playing && ctl.seek == null && !stopped) await new Promise<void>((r) => { wake = r; });
          if (ctl?.seek != null) continue;
          if (index + 1 >= count && ctl && !ctl.loop) { player.running = false; ctl.playing = false; this.progress(ctl.id, false, index, count); continue; }
          index = (index + 1) % count;
        }
      } catch { /* broken frame: stays on the last good one */ }
      drop();
      dec.close();
    })();
    return player;
  }

  private video(c: MediaCandidate): Player | null {
    const player: Player = { asset: c.asset, kind: 'video', lastSeen: performance.now(), running: true, stop: () => {} };
    let stopped = false;
    let url = '';
    let ctl: MediaControl | null = null;
    const video = document.createElement('video');
    video.muted = true;
    video.loop = true;
    video.playsInline = true;
    video.setAttribute('playsinline', '');
    video.preload = 'auto';
    const apply = () => {
      if (!ctl || !video.src) return;
      video.loop = ctl.loop;
      video.playbackRate = ctl.speed > 0 ? ctl.speed : 1;
      video.volume = Math.max(0, Math.min(1, ctl.volume));
      video.muted = ctl.muted;
      if (ctl.seek != null && Number.isFinite(ctl.seek)) { video.currentTime = Math.max(0, ctl.seek); ctl.seek = null; }
      if (ctl.playing && video.paused) {
        // Sound needs a user gesture on most browsers: play muted rather than not at all.
        video.play().catch(() => { video.muted = true; return video.play(); }).catch(() => {});
      } else if (!ctl.playing && !video.paused) video.pause();
      player.running = ctl.playing;
      this.onChange();
    };
    player.control = (next) => { ctl = next; apply(); };
    const progress = () => {
      if (ctl) this.progress(ctl.id, !video.paused, video.currentTime, Number.isFinite(video.duration) ? video.duration : 0);
    };
    video.addEventListener('timeupdate', progress);
    video.addEventListener('pause', progress);
    video.addEventListener('play', progress);
    video.addEventListener('seeked', () => { progress(); this.onChange(); });
    video.addEventListener('ended', () => { player.running = false; if (ctl) ctl.playing = false; progress(); });
    player.stop = () => {
      stopped = true;
      video.pause();
      video.removeAttribute('src');
      video.load();
      if (url) URL.revokeObjectURL(url);
      player.texture?.destroy(true);
      player.texture = undefined;
    };
    void (async () => {
      const blob = await this.source.blob(c.asset);
      if (!blob || stopped || this.dead) { this.failed(player); return; }
      url = URL.createObjectURL(blob);
      video.src = url;
      try { await video.play(); } catch { this.failed(player); return; }
      if (stopped) return;
      const source = new VideoSource({ resource: video, autoPlay: true, loop: true, muted: true, playsinline: true });
      player.texture = new Texture({ source });
      apply(); // what the core asked for before the file was here
      this.onChange();
    })();
    return player;
  }

  private loadPoster(asset: string, want: number, now: number) {
    const poster: Poster = { lastSeen: now, loading: true, bytes: 0 };
    this.posters.set(asset, poster);
    this.posterLoads++;
    void (async () => {
      let url = '';
      const video = document.createElement('video');
      try {
        const blob = await this.source.blob(asset);
        if (!blob) { this.posters.delete(asset); return; }
        url = URL.createObjectURL(blob);
        video.muted = true; video.playsInline = true; video.preload = 'auto'; video.src = url;
        await new Promise<void>((resolve, reject) => {
          video.onloadeddata = () => { video.currentTime = Math.min(0.001, video.duration || 0); };
          video.onseeked = () => resolve();
          video.onerror = () => reject(new Error('video'));
        });
        const [w, h] = posterSize(video.videoWidth, video.videoHeight, want, this.limits.posterSide);
        const bitmap = await createImageBitmap(video, { resizeWidth: w, resizeHeight: h, resizeQuality: 'medium' });
        if (this.dead || !this.posters.has(asset)) { bitmap.close(); return; }
        const source = new ImageSource({ resource: bitmap, alphaMode: 'premultiply-alpha-on-upload' });
        source.autoGarbageCollect = false;
        this.renderer.texture.initSource(source);
        bitmap.close();
        poster.texture = new Texture({ source });
        poster.bytes = w * h * 4;
        this.onChange();
      } catch { /* no poster: the placeholder stays */ } finally {
        poster.loading = false;
        this.posterLoads--;
        if (url) URL.revokeObjectURL(url);
        video.removeAttribute('src');
      }
    })();
  }

  /** Drops every player and poster (board reset, lost context). What the core asked for (controls) stays. */
  clear() {
    for (const p of this.players.values()) p.stop();
    this.players.clear();
    for (const p of this.posters.values()) p.texture?.destroy(true);
    this.posters.clear();
  }

  destroy() { if (activeMediaPool === this) activeMediaPool = null; this.dead = true; this.controls.clear(); this.clear(); }
}
