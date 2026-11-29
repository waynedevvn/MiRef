#!/usr/bin/env node
/**
 * Standalone CLI lint script: fails if any `.svelte` file under `web/src/ui` contains a user-visible text literal.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse } from 'svelte/compiler';

const USER_VISIBLE_ATTRS = new Set(['title', 'placeholder', 'alt', 'aria-label']);

function lineOf(source, offset) {
  let line = 1;
  for (let i = 0; i < offset && i < source.length; i += 1) {
    if (source.charCodeAt(i) === 10) line += 1;
  }
  return line;
}

function walk(node, source, file, violations) {
  if (!node || typeof node !== 'object') return;
  if (node.type === 'Text') {
    const trimmed = String(node.data ?? '').trim();
    if (trimmed.length > 0) {
      violations.push({
        file,
        line: lineOf(source, node.start ?? 0),
        reason: `user-visible text literal in template: ${JSON.stringify(trimmed)}`,
      });
    }
    return;
  }
  if (node.type === 'StyleDirective' || node.type === 'ClassDirective' || node.type === 'BindDirective' || node.type === 'OnDirective' || node.type === 'TransitionDirective' || node.type === 'AnimateDirective' || node.type === 'UseDirective' || node.type === 'LetDirective') {
    return;
  }
  if (node.type === 'Attribute') {
    if (USER_VISIBLE_ATTRS.has(node.name) && Array.isArray(node.value)) {
      for (const part of node.value) {
        if (part && part.type === 'Text' && String(part.data ?? '').trim().length > 0) {
          violations.push({
            file,
            line: lineOf(source, part.start ?? node.start ?? 0),
            reason: `user-visible literal in ${node.name} attribute: ${JSON.stringify(part.data)}`,
          });
        }
      }
    }
    return;
  }
  for (const [key, val] of Object.entries(node)) {
    if (key === 'instance' || key === 'module' || key === 'css' || key === 'options' || key === 'comments') continue;
    if (Array.isArray(val)) {
      for (const item of val) walk(item, source, file, violations);
    } else if (val && typeof val === 'object' && typeof val.type === 'string') {
      walk(val, source, file, violations);
    }
  }
}

function collectSvelteFiles(dir) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...collectSvelteFiles(full));
    else if (entry.name.endsWith('.svelte')) out.push(full);
  }
  return out.sort();
}

const here = path.dirname(fileURLToPath(import.meta.url));
const targetDir = process.argv[2] ? path.resolve(process.argv[2]) : path.resolve(here, '../../src/ui');
const files = collectSvelteFiles(targetDir);
const violations = [];
for (const file of files) {
  const source = fs.readFileSync(file, 'utf8');
  walk(parse(source, { modern: true }).fragment, source, file, violations);
}
if (violations.length > 0) {
  for (const v of violations) console.error(`${v.file}:${v.line}: ${v.reason}`);
  process.exit(1);
}
console.log(`lint-no-text: OK (${files.length} Svelte files checked)`);
