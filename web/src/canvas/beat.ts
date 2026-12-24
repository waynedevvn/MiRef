// Even animation: a frame can appear only on a display refresh, so each is given to the refresh nearest to its due time.

/** Milliseconds between refreshes, learned from the refreshes themselves. */
export class Refresh {
  period = 1000 / 60;
  private last = 0;
  private odd = 0;

  note(at: number) {
    const gap = at - this.last;
    this.last = at;
    if (gap < 3 || gap > 50) return;
    // A skipped refresh is no slower display; ten in a row are.
    if (gap > this.period * 1.5 && ++this.odd < 10) return;
    this.period = gap > this.period * 1.5 || gap < this.period * 0.67 ? gap : this.period + (gap - this.period) * 0.1;
    this.odd = 0;
  }

  /** Whether `step` is a whole number of refreshes: frames then follow the refreshes, or the two would drift apart. */
  whole(step: number): boolean {
    const n = Math.round(step / this.period);
    return n >= 1 && Math.abs(n * this.period - step) < step * 0.02;
  }

  /** Waits for the refresh nearest to `due`; its time. A hidden page has none, so the clock stands in. */
  async near(due: number): Promise<number> {
    const early = due - performance.now() - 40;
    if (early > 0) await new Promise((r) => setTimeout(r, early));
    for (;;) {
      const at = await next();
      this.note(at);
      if (at + this.period / 2 >= due) return at;
    }
  }
}

function next(): Promise<number> {
  return new Promise((resolve) => {
    if (typeof requestAnimationFrame !== 'function') { setTimeout(() => resolve(performance.now()), 4); return; }
    const late = setTimeout(() => { cancelAnimationFrame(frame); resolve(performance.now()); }, 250);
    const frame = requestAnimationFrame((at) => { clearTimeout(late); resolve(at); });
  });
}
