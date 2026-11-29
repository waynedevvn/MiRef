import fs from 'node:fs';
import path from 'node:path';
import { parse } from 'svelte/compiler';

const USER_VISIBLE_ATTRS = new Set(['title', 'placeholder', 'alt', 'aria-label']);

export interface LintViolation {
  file: string;
  line: number;
  reason: string;
}

function lineOf(source: string, offset: number): number {
  let line = 1;
  for (let i = 0; i < offset && i < source.length; i += 1) {
    if (source.charCodeAt(i) === 10) line += 1;
  }
  return line;
}

function walk(node: unknown, source: string, file: string, violations: LintViolation[]): void {
  if (!node || typeof node !== 'object') return;
  const rec = node as Record<string, unknown>;

  if (rec.type === 'Text') {
    const trimmed = String(rec.data ?? '').trim();
    if (trimmed.length > 0) {
      violations.push({
        file,
        line: lineOf(source, Number(rec.start ?? 0)),
        reason: `user-visible text literal in template: ${JSON.stringify(trimmed)}`,
      });
    }
    return;
  }

  if (rec.type === 'StyleDirective' || rec.type === 'ClassDirective' || rec.type === 'BindDirective' || rec.type === 'OnDirective' || rec.type === 'TransitionDirective' || rec.type === 'AnimateDirective' || rec.type === 'UseDirective' || rec.type === 'LetDirective') {
    return;
  }

  if (rec.type === 'Attribute') {
    const name = String(rec.name ?? '');
    if (USER_VISIBLE_ATTRS.has(name) && Array.isArray(rec.value)) {
      for (const part of rec.value as Array<Record<string, unknown>>) {
        if (part && part.type === 'Text' && String(part.data ?? '').trim().length > 0) {
          violations.push({
            file,
            line: lineOf(source, Number(part.start ?? rec.start ?? 0)),
            reason: `user-visible literal in ${name} attribute: ${JSON.stringify(part.data)}`,
          });
        }
      }
    }
    return;
  }

  for (const [key, val] of Object.entries(rec)) {
    if (key === 'instance' || key === 'module' || key === 'css' || key === 'options' || key === 'comments') {
      continue;
    }
    if (Array.isArray(val)) {
      for (const item of val) walk(item, source, file, violations);
    } else if (val && typeof val === 'object' && typeof (val as Record<string, unknown>).type === 'string') {
      walk(val, source, file, violations);
    }
  }
}

export function lintSvelteSource(source: string, file = '<memory>'): LintViolation[] {
  const ast = parse(source, { modern: true });
  const violations: LintViolation[] = [];
  walk(ast.fragment, source, file, violations);
  return violations;
}

function collectSvelteFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...collectSvelteFiles(full));
    else if (entry.name.endsWith('.svelte')) out.push(full);
  }
  return out.sort();
}

export function lintUiDir(dir: string): { files: string[]; violations: LintViolation[] } {
  const files = collectSvelteFiles(dir);
  const violations: LintViolation[] = [];
  for (const file of files) {
    const source = fs.readFileSync(file, 'utf8');
    violations.push(...lintSvelteSource(source, file));
  }
  return { files, violations };
}
