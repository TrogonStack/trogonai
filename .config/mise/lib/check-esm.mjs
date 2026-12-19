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
const WORKFLOW_FORBIDDEN_NODE_ACTION = new RegExp(
  `^[ \\t]*(?:-[ \\t]*)?uses[ \\t]*:[ \\t]*['"]?(${'actions/setup-node'}|${'pnpm/action-setup'})(?:@|['"]|[ \\t]|#|$)`,
  'gm',
);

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
    const seenLines = new Set();
    for (const match of content.matchAll(WORKFLOW_FORBIDDEN_NODE_ACTION)) {
      const lineNumber = lineNumberAt(content, match.index ?? 0);
      if (seenLines.has(lineNumber)) {
        continue;
      }
      seenLines.add(lineNumber);
      violations.push(
        `${normalized}:${lineNumber}: use jdx/mise-action with .config/mise/config.toml instead of ${match[1]}`,
      );
    }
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
