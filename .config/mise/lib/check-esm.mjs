#!/usr/bin/env node

import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import path from 'node:path';

const CJS_EXT = `.${'cjs'}`;
const CTS_EXT = `.${'cts'}`;
const CJS_EXTENSIONS = new Set([CJS_EXT, CTS_EXT]);
const JS_EXTENSIONS = new Set(['.js', '.jsx', '.mjs', '.mts', '.ts', '.tsx']);
// Non-JS extensions are scanned for embedded `node -e` CommonJS snippets and script paths.
const EMBEDDED_TEXT_EXTENSIONS = new Set(['.bazel', '.bzl', '.ps1', '.py', '.rs', '.sh', '.yaml', '.yml']);
const IGNORED_LOCKFILES = new Set([
  'Cargo.lock',
  'MODULE.bazel.lock',
  'mise.lock',
  'package-lock.json',
  'pnpm-lock.yaml',
  'uv.lock',
]);

// Narrow per-rule allowlist strictly for third-party upstream artifacts and synthetic compatibility fixtures.
const ALLOWED_RULES_BY_FILE = new Map([
  ['.config/bazel/BUILD.bazel', new Set(['cjs-ref'])],
  ['rsworkspace/crates/harness/trogonai-harness-guidance/src/scan.rs', new Set(['cjs-ref'])],
  [
    'rsworkspace/crates/platform/trogon-claude-agent-sdk/.config/mise/lib/claude-sdk-freshness/connector_vetting_probes.mjs',
    new Set(['module-exports']),
  ],
  ['tsworkspace/packages/sandbox-wasm-host/tests/owned-browser-node-command.test.js', new Set(['cjs-ref'])],
]);

// Constructed from fragments so this checker can scan itself without self-allowlisting.
const REQUIRE_JS_PATTERN = new RegExp(`(?<![\\w.$])${'req'}${'uire'}\\s*\\(\\s*['"\`]`, 'g');
const REQUIRE_EMBEDDED_PATTERN = new RegExp(`(?<![\\w.$])${'req'}${'uire'}\\s*\\(\\s*(['"\`])[^'"\`\\r\\n]+\\1\\s*\\)`, 'g');
const MODULE_EXPORTS_PATTERN = new RegExp(`\\b${'module'}\\.${'exports'}\\b`, 'g');
const CJS_REF_PATTERN = new RegExp(`\\.${'cjs'}\\b`, 'g');
const REQUIRE_MESSAGE = `CommonJS ${'req'}${'uire'}() is forbidden`;
const MODULE_EXPORTS_MESSAGE = `CommonJS ${'module'}.${'exports'} is forbidden`;
const CJS_REF_MESSAGE = `${CJS_EXT} reference is forbidden`;
const TSCONFIG_COMMONJS = /"module"\s*:\s*"commonjs"/i;
const FORBIDDEN_WORKFLOW_ACTION = new RegExp(`^(${'actions/setup-node'}|${'pnpm/action-setup'})(?:@|$)`);
const YAML_BLOCK_SCALAR_HEADER = /^[|>](?:\d+[+-]?|[+-]\d*)?$/;

function splitYamlMapping(line) {
  let i = 0;
  while (i < line.length) {
    while (i < line.length && (line[i] === ' ' || line[i] === '\t')) i += 1;
    if (line[i] === '-' && (i + 1 === line.length || line[i + 1] === ' ' || line[i + 1] === '\t')) {
      i += 1;
      continue;
    }
    break;
  }
  const keyIndent = i;
  if (i >= line.length) return null;

  let colon = -1;
  if (line[i] === '"') {
    i += 1;
    while (i < line.length) {
      if (line[i] === '\\') i += 2;
      else if (line[i] === '"') {
        i += 1;
        break;
      } else i += 1;
    }
    while (i < line.length && (line[i] === ' ' || line[i] === '\t')) i += 1;
    if (line[i] === ':') colon = i;
  } else if (line[i] === "'") {
    i += 1;
    while (i < line.length) {
      if (line[i] === "'") {
        if (line[i + 1] === "'") i += 2;
        else {
          i += 1;
          break;
        }
      } else i += 1;
    }
    while (i < line.length && (line[i] === ' ' || line[i] === '\t')) i += 1;
    if (line[i] === ':') colon = i;
  } else {
    while (i < line.length) {
      const ch = line[i];
      if (ch === '{' || ch === '}' || ch === '[' || ch === ']' || ch === ',') return null;
      if (ch === ':' && (i + 1 === line.length || line[i + 1] === ' ' || line[i + 1] === '\t')) {
        colon = i;
        break;
      }
      i += 1;
    }
  }

  if (colon === -1) return null;

  const key = unquoteYamlScalar(line.slice(keyIndent, colon));
  if (key === '') return null;
  const rawVal = line.slice(colon + 1).trim();
  return { keyIndent, key, rawVal };
}

function stripYamlComment(line) {
  let quote = null;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (quote === '"') {
      if (ch === '\\') {
        i += 1;
      } else if (ch === '"') {
        quote = null;
      }
    } else if (quote === "'") {
      if (ch === "'") {
        if (line[i + 1] === "'") {
          i += 1;
        } else {
          quote = null;
        }
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === '#' && (i === 0 || line[i - 1] === ' ' || line[i - 1] === '\t')) {
      return line.slice(0, i);
    }
  }
  return line;
}

function unquoteYamlScalar(raw) {
  const trimmed = raw.trim();
  if (trimmed.length >= 2 && trimmed.startsWith("'") && trimmed.endsWith("'")) {
    return trimmed.slice(1, -1).replaceAll("''", "'");
  }
  if (trimmed.length >= 2 && trimmed.startsWith('"') && trimmed.endsWith('"')) {
    try {
      return JSON.parse(trimmed);
    } catch {
      return trimmed.slice(1, -1);
    }
  }
  return trimmed;
}

function scanFlowMappingUses(text) {
  const values = [];
  let quote = null;
  let tokenStart = 0;
  const parts = [];
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (quote === '"') {
      if (ch === '\\') i += 1;
      else if (ch === '"') quote = null;
    } else if (quote === "'") {
      if (ch === "'") {
        if (text[i + 1] === "'") i += 1;
        else quote = null;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === ',' || ch === '{' || ch === '}' || ch === '[' || ch === ']') {
      parts.push(text.slice(tokenStart, i));
      tokenStart = i + 1;
    }
  }
  parts.push(text.slice(tokenStart));

  for (const part of parts) {
    const entry = splitYamlMapping(part);
    if (!entry) continue;
    if (entry.key === 'uses' && entry.rawVal) {
      values.push(unquoteYamlScalar(entry.rawVal));
    }
  }
  return values;
}

function countFlowDelta(text) {
  let delta = 0;
  let quote = null;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (quote === '"') {
      if (ch === '\\') i += 1;
      else if (ch === '"') quote = null;
    } else if (quote === "'") {
      if (ch === "'") {
        if (text[i + 1] === "'") i += 1;
        else quote = null;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === '{' || ch === '[') {
      delta += 1;
    } else if (ch === '}' || ch === ']') {
      delta -= 1;
    }
  }
  return delta;
}

function checkWorkflowUses(normalized, content) {
  const violations = [];
  const seenLines = new Set();
  const reportIfForbidden = (value, lineNumber) => {
    const match = FORBIDDEN_WORKFLOW_ACTION.exec(value.trim());
    if (!match || seenLines.has(lineNumber)) return;
    seenLines.add(lineNumber);
    violations.push(
      `${normalized}:${lineNumber}: use jdx/mise-action with .config/mise/config.toml instead of ${match[1]}`,
    );
  };

  const lines = content.split(/\r?\n/);
  let blockScalar = null;
  let pendingUses = null;
  let flowDepth = 0;

  const flushBlockScalar = () => {
    if (blockScalar?.forUses) {
      reportIfForbidden(blockScalar.lines.join(' '), blockScalar.usesLine);
    }
    blockScalar = null;
  };

  for (let i = 0; i < lines.length; i += 1) {
    const lineNumber = i + 1;
    const rawLine = lines[i];
    const indent = /^[ ]*/.exec(rawLine)[0].length;
    const rawTrimmed = rawLine.trim();

    if (blockScalar !== null) {
      if (rawTrimmed === '') continue;
      if (indent > blockScalar.parentIndent) {
        if (blockScalar.forUses) {
          blockScalar.lines.push(rawTrimmed);
        }
        continue;
      }
      flushBlockScalar();
    }

    const cleanLine = stripYamlComment(rawLine);
    const trimmed = cleanLine.trim();
    if (trimmed === '') continue;

    if (pendingUses !== null) {
      if (indent > pendingUses.parentIndent) {
        reportIfForbidden(unquoteYamlScalar(trimmed), pendingUses.lineNumber);
        pendingUses = null;
        continue;
      }
      pendingUses = null;
    }

    if (flowDepth > 0) {
      for (const value of scanFlowMappingUses(cleanLine)) {
        reportIfForbidden(value, lineNumber);
      }
      flowDepth = Math.max(0, flowDepth + countFlowDelta(cleanLine));
      continue;
    }

    const flowItem = trimmed.replace(/^(?:-[ \t]+)+/, '');
    if (flowItem.startsWith('{') || flowItem.startsWith('[')) {
      for (const value of scanFlowMappingUses(flowItem)) {
        reportIfForbidden(value, lineNumber);
      }
      flowDepth = Math.max(0, countFlowDelta(flowItem));
      continue;
    }

    const entry = splitYamlMapping(cleanLine);
    if (!entry) continue;
    const { keyIndent, key, rawVal } = entry;

    if (YAML_BLOCK_SCALAR_HEADER.test(rawVal)) {
      blockScalar = { parentIndent: keyIndent, forUses: key === 'uses', usesLine: lineNumber, lines: [] };
      continue;
    }

    if (key === 'uses') {
      if (rawVal === '') {
        pendingUses = { parentIndent: indent, lineNumber };
      } else {
        reportIfForbidden(unquoteYamlScalar(rawVal), lineNumber);
      }
      continue;
    }

    if (rawVal.startsWith('{') || rawVal.startsWith('[')) {
      for (const value of scanFlowMappingUses(rawVal)) {
        reportIfForbidden(value, lineNumber);
      }
      flowDepth = Math.max(0, countFlowDelta(rawVal));
    }
  }

  flushBlockScalar();
  return violations;
}

function lineNumberAt(content, index) {
  let line = 1;
  for (let i = 0; i < index; i += 1) {
    if (content.charCodeAt(i) === 10) {
      line += 1;
    }
  }
  return line;
}

export function checkFile(relativePath, content) {
  const violations = [];
  const normalized = relativePath.replaceAll('\\', '/');
  const basename = path.posix.basename(normalized);
  const ext = path.posix.extname(normalized);

  if (IGNORED_LOCKFILES.has(basename)) {
    return violations;
  }

  if (CJS_EXTENSIONS.has(ext)) {
    violations.push(`${normalized}: CommonJS file extension ${ext} is forbidden`);
    return violations;
  }

  if (basename === 'package.json' && !normalized.startsWith('.config/mise/locks/')) {
    const manifest = JSON.parse(content);
    if (manifest.type !== 'module') {
      violations.push(`${normalized}: package.json must set "type": "module"`);
    }
    return violations;
  }

  if (basename.startsWith('tsconfig') && basename.endsWith('.json')) {
    if (TSCONFIG_COMMONJS.test(content)) {
      violations.push(`${normalized}: tsconfig must not target CommonJS`);
    }
    return violations;
  }

  const isWorkflow =
    normalized.startsWith('.github/workflows/') && (ext === '.yml' || ext === '.yaml');
  if (isWorkflow) {
    violations.push(...checkWorkflowUses(normalized, content));
  }

  const isJs = JS_EXTENSIONS.has(ext);
  const isMiseTask = normalized.startsWith('.config/mise/tasks/') && ext === '';
  const isEmbedded = EMBEDDED_TEXT_EXTENSIONS.has(ext) || basename.includes('Dockerfile') || isMiseTask;
  if (!isJs && !isEmbedded) {
    return violations;
  }

  const rules = [
    { id: 'require-call', pattern: isJs ? REQUIRE_JS_PATTERN : REQUIRE_EMBEDDED_PATTERN, message: REQUIRE_MESSAGE },
    { id: 'module-exports', pattern: MODULE_EXPORTS_PATTERN, message: MODULE_EXPORTS_MESSAGE },
    { id: 'cjs-ref', pattern: CJS_REF_PATTERN, message: CJS_REF_MESSAGE },
  ];

  const allowedRules = ALLOWED_RULES_BY_FILE.get(normalized);
  for (const rule of rules) {
    if (allowedRules?.has(rule.id)) {
      continue;
    }
    const seenLines = new Set();
    for (const match of content.matchAll(rule.pattern)) {
      const lineNumber = lineNumberAt(content, match.index ?? 0);
      if (seenLines.has(lineNumber)) {
        continue;
      }
      seenLines.add(lineNumber);
      violations.push(`${normalized}:${lineNumber}: ${rule.message}`);
    }
  }

  return violations;
}

export function checkRepository(root) {
  const files = execFileSync('git', ['ls-files', '-z'], {
    cwd: root,
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  })
    .split('\0')
    .filter(Boolean);
  const violations = [];
  for (const relativePath of files) {
    const absolutePath = path.join(root, relativePath);
    let content;
    try {
      content = readFileSync(absolutePath, 'utf8');
    } catch {
      continue;
    }
    violations.push(...checkFile(relativePath, content));
  }
  return violations;
}

if (import.meta.main) {
  const root =
    process.env.MISE_PROJECT_ROOT ||
    execFileSync('git', ['rev-parse', '--show-toplevel'], { encoding: 'utf8' }).trim();
  const violations = checkRepository(root);
  if (violations.length > 0) {
    for (const violation of violations) {
      console.error(violation);
    }
    process.exitCode = 1;
  }
}
