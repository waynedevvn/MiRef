// Ports and worker counts for the Playwright configs, so two runs on one machine (two worktrees, a QA run next to a
// worker) never share a server or a relay port, and every config uses the CPU it has.
//
// A config file is evaluated in the runner and again in every worker process. The runner picks the ports once and
// writes them into process.env; workers are started after that and inherit the same values.
import { execFileSync } from 'node:child_process';
import { availableParallelism } from 'node:os';

/** Workers for a suite: `env` (when set) or every core but two (at least 1). */
export function workers(env?: string, cap = Infinity): number {
  const set = Number(env);
  if (Number.isFinite(set) && set > 0) return Math.floor(set);
  return Math.max(1, Math.min(cap, availableParallelism() - 2));
}

// Finds `count` consecutive free loopback ports, synchronously (config files cannot await): a tiny node script binds
// them and prints the first. Starts at a random place in 20000-59999 so parallel runs rarely race for the same range.
const FIND = `
const net = require('net');
const count = Number(process.argv[1]);
const tryBind = (p) => new Promise((ok) => {
  const s = net.createServer();
  s.once('error', () => ok(null));
  s.listen(p, '127.0.0.1', () => ok(s));
});
(async () => {
  for (let n = 0; n < 200; n++) {
    const base = 20000 + Math.floor(Math.random() * (40000 - count));
    const held = [];
    let ok = true;
    for (let i = 0; i < count && ok; i++) { const s = await tryBind(base + i); if (s) held.push(s); else ok = false; }
    for (const s of held) s.close();
    if (ok) { console.log(base); return; }
  }
  process.exit(1);
})();`;

export function freePorts(count = 1): number {
  return Number(execFileSync(process.execPath, ['-e', FIND, String(count)], { encoding: 'utf8' }).trim());
}

/** The port in env `name`, or a free one stored there for the workers. */
export function portFromEnv(name: string, count = 1): number {
  if (!process.env[name]) process.env[name] = String(freePorts(count));
  return Number(process.env[name]);
}

/**
 * Shared settings of the harness suites (tests/{canvas,input,media,overlay,text,ui,platform}): a vite dev server of
 * this worktree on a free port (never `reuseExistingServer`: port 1430 may be another worktree's server serving other
 * code), CPU-based workers, and the `@perf` split.
 *
 * Tests tagged `@perf` measure time (frame rate, main-thread blocking, per-update cost): they only run with
 * MIREF_PW_PERF=1, alone (one worker), so other tests do not steal their CPU. Everything else runs in parallel.
 * MIREF_PW_WORKERS overrides the worker count; MIREF_PW_OUT / MIREF_PW_JSON set the output folder and a JSON report.
 */
export function harness(opts: { url?: string } = {}) {
  const port = portFromEnv('MIREF_PW_PORT');
  const baseURL = `http://127.0.0.1:${port}`;
  const perf = process.env.MIREF_PW_PERF === '1';
  const reporter: [string, Record<string, unknown>?][] = [['list']];
  if (process.env.MIREF_PW_JSON) reporter.push(['json', { outputFile: process.env.MIREF_PW_JSON }]);
  return {
    baseURL,
    grep: perf ? /@perf\b/ : undefined,
    grepInvert: perf ? undefined : /@perf\b/,
    workers: perf ? 1 : workers(process.env.MIREF_PW_WORKERS),
    fullyParallel: true,
    outputDir: process.env.MIREF_PW_OUT,
    reporter: reporter as never,
    webServer: {
      cwd: '../..',
      command: `pnpm exec vite --host 127.0.0.1 --port ${port} --strictPort`,
      url: `${baseURL}${opts.url ?? '/'}`,
      reuseExistingServer: false,
      timeout: 60000,
    },
  };
}
