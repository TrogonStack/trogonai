/**
 * Determinism lint: finds direct nondeterministic calls inside workflow bodies
 * (see docs/determinism.md). Syntactic only; needs the optional `typescript`
 * peer dependency and is never imported by the runtime entry point.
 */

import ts from "typescript";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

export const OPT_OUT_DIRECTIVE = "durable-nats-allow-nondeterminism";

export interface LintFinding {
  file: string;
  line: number;
  column: number;
  /** Source text of the offending expression. */
  call: string;
  message: string;
  /** What to use inside a workflow body instead. */
  replacement: string;
}

const STEP_METHODS = new Set(["step", "run", "beginStep", "beginRun", "rpc", "beginRpc", "detached"]);
const FS_MODULE = /^(node:)?fs(\/promises)?$/;
const NET_MODULE = /^(node:)?(http|https|http2|net|tls|dgram)$/;
const CRYPTO_MODULE = /^(node:)?crypto$/;
const UUID_MODULE = "uuid";
const UUID_EXPORTS = new Set(["v1", "v4", "v6", "v7"]);

const IN_STEP = "run it inside yield* ctx.step(fn), whose result is recorded";
const USE_UUID = "yield* ctx.uuid()";

export function lintSource(fileName: string, text: string): LintFinding[] {
  const sf = ts.createSourceFile(fileName, text, ts.ScriptTarget.Latest, true);
  const findings = new Map<number, LintFinding>();
  const fsNames = new Set<string>();
  const netNames = new Set<string>();
  const cryptoNamespaces = new Set<string>();
  const randomUuidNames = new Set<string>();
  const uuidNamespaces = new Set<string>();
  const uuidNames = new Set<string>();
  const functions = new Map<string, ts.FunctionLikeDeclaration>();

  collectBindings(sf);
  for (const body of workflowBodies(sf)) scan(body);
  return [...findings.values()].sort((a, b) => a.line - b.line || a.column - b.column);

  function collectBindings(root: ts.Node): void {
    const visit = (node: ts.Node): void => {
      if (ts.isImportDeclaration(node) && ts.isStringLiteral(node.moduleSpecifier)) {
        const moduleName = node.moduleSpecifier.text;
        const target = FS_MODULE.test(moduleName)
          ? fsNames
          : NET_MODULE.test(moduleName)
            ? netNames
            : undefined;
        const clause = node.importClause;
        if (clause) {
          const bindings = clause.namedBindings;
          if (target) {
            if (clause.name) target.add(clause.name.text);
            if (bindings && ts.isNamespaceImport(bindings)) target.add(bindings.name.text);
            if (bindings && ts.isNamedImports(bindings)) for (const el of bindings.elements) target.add(el.name.text);
          }
          if (CRYPTO_MODULE.test(moduleName)) {
            if (clause.name) cryptoNamespaces.add(clause.name.text);
            if (bindings && ts.isNamespaceImport(bindings)) cryptoNamespaces.add(bindings.name.text);
            if (bindings && ts.isNamedImports(bindings)) {
              for (const el of bindings.elements) {
                const imported = el.propertyName?.text ?? el.name.text;
                if (imported === "randomUUID") randomUuidNames.add(el.name.text);
              }
            }
          }
          if (moduleName === UUID_MODULE) {
            if (clause.name) uuidNamespaces.add(clause.name.text);
            if (bindings && ts.isNamespaceImport(bindings)) uuidNamespaces.add(bindings.name.text);
            if (bindings && ts.isNamedImports(bindings)) {
              for (const el of bindings.elements) {
                const imported = el.propertyName?.text ?? el.name.text;
                if (UUID_EXPORTS.has(imported)) uuidNames.add(el.name.text);
              }
            }
          }
        }
      }
      if (ts.isFunctionDeclaration(node) && node.name && node.body) functions.set(node.name.text, node);
      if (
        ts.isVariableDeclaration(node) &&
        ts.isIdentifier(node.name) &&
        node.initializer &&
        (ts.isFunctionExpression(node.initializer) || ts.isArrowFunction(node.initializer))
      ) {
        functions.set(node.name.text, node.initializer);
      }
      ts.forEachChild(node, visit);
    };
    visit(root);
  }

  function workflowBodies(root: ts.Node): ts.FunctionLikeDeclaration[] {
    const bodies = new Set<ts.FunctionLikeDeclaration>();
    const visit = (node: ts.Node): void => {
      if (ts.isFunctionLike(node) && isWorkflowFunction(node as ts.FunctionLikeDeclaration)) {
        bodies.add(node as ts.FunctionLikeDeclaration);
      }
      if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression) && node.expression.name.text === "register") {
        const fnArg = node.arguments[1];
        const resolved = fnArg && ts.isIdentifier(fnArg) ? functions.get(fnArg.text) : fnArg;
        if (resolved && (ts.isFunctionExpression(resolved) || ts.isArrowFunction(resolved) || ts.isFunctionDeclaration(resolved))) {
          if (resolved.asteriskToken) bodies.add(resolved);
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(root);
    return [...bodies].filter((fn) => fn.body && !isOptedOut(fn));
  }

  function isWorkflowFunction(fn: ts.FunctionLikeDeclaration): boolean {
    if (!fn.asteriskToken || !fn.body) return false;
    const first = fn.parameters[0];
    if (!first) return false;
    if (first.type) {
      const name = ts.isTypeReferenceNode(first.type) ? first.type.typeName.getText(sf) : "";
      return name === "Context" || name.endsWith(".Context");
    }
    return ts.isIdentifier(first.name) && first.name.text === "ctx";
  }

  function isOptedOut(fn: ts.Node): boolean {
    let node: ts.Node | undefined = fn;
    while (node) {
      const ranges = ts.getLeadingCommentRanges(sf.text, node.getFullStart()) ?? [];
      if (ranges.some((r) => sf.text.slice(r.pos, r.end).includes(OPT_OUT_DIRECTIVE))) return true;
      const parent: ts.Node | undefined = node.parent;
      if (
        parent &&
        (ts.isVariableDeclaration(parent) ||
          ts.isVariableDeclarationList(parent) ||
          ts.isVariableStatement(parent) ||
          ts.isPropertyAssignment(parent) ||
          ts.isExportAssignment(parent))
      ) {
        node = parent;
      } else {
        break;
      }
    }
    return false;
  }

  function scan(fn: ts.FunctionLikeDeclaration): void {
    const first = fn.parameters[0];
    const contextName = first && ts.isIdentifier(first.name) ? first.name.text : undefined;
    const visit = (node: ts.Node): void => {
      if (node !== fn && ts.isFunctionLike(node) && isStepCallback(node)) return;
      inspect(node, contextName);
      ts.forEachChild(node, visit);
    };
    if (fn.body) visit(fn.body);
  }

  function isStepCallback(node: ts.Node): boolean {
    const parent = node.parent;
    return (
      !!parent &&
      ts.isCallExpression(parent) &&
      parent.arguments.includes(node as ts.Expression) &&
      ts.isPropertyAccessExpression(parent.expression) &&
      STEP_METHODS.has(parent.expression.name.text)
    );
  }

  function report(node: ts.Node, message: string, replacement: string): void {
    const start = node.getStart(sf);
    if (findings.has(start)) return;
    const { line, character } = sf.getLineAndCharacterOfPosition(start);
    findings.set(start, { file: fileName, line: line + 1, column: character + 1, call: node.getText(sf), message, replacement });
  }

  function inspect(node: ts.Node, contextName: string | undefined): void {
    if (ts.isNewExpression(node) && node.expression.getText(sf) === "Date" && (node.arguments?.length ?? 0) === 0) {
      report(node, "new Date() reads the wall clock", "yield* ctx.now()");
      return;
    }
    if (ts.isCallExpression(node)) {
      const callee = node.expression.getText(sf).replace(/^globalThis\./, "");
      switch (callee) {
        case "Date.now":
        case "performance.now":
          report(node, `${callee}() reads the clock`, "yield* ctx.now()");
          return;
        case "Math.random":
          report(node, "Math.random() is a different value on every run", "yield* ctx.random()");
          return;
        case "crypto.randomUUID":
          report(node, `${callee}() generates a UUID outside the journal`, USE_UUID);
          return;
        case "crypto.getRandomValues":
        case "crypto.randomBytes":
        case "crypto.randomInt":
          report(node, `${callee}() is a different value on every run`, "yield* ctx.random(), or generate it inside yield* ctx.step(fn)");
          return;
        case "fetch":
          report(node, "fetch() performs network I/O", IN_STEP);
          return;
        case "setTimeout":
        case "setInterval":
          report(node, `${callee}() sleeps outside the journal`, "yield* ctx.sleep(ms)");
          return;
      }
      const root = rootIdentifier(node.expression);
      if (root) {
        const member = callee.startsWith(`${root}.`) ? callee.slice(root.length + 1) : "";
        if (ts.isIdentifier(node.expression) && randomUuidNames.has(root)) {
          report(node, `${callee}() generates a UUID outside the journal`, USE_UUID);
          return;
        }
        if (ts.isIdentifier(node.expression) && uuidNames.has(root)) {
          report(node, `${callee}() generates a UUID outside the journal`, USE_UUID);
          return;
        }
        if (cryptoNamespaces.has(root) && member === "randomUUID") {
          report(node, `${callee}() generates a UUID outside the journal`, USE_UUID);
          return;
        }
        if (uuidNamespaces.has(root) && UUID_EXPORTS.has(member)) {
          report(node, `${callee}() generates a UUID outside the journal`, USE_UUID);
          return;
        }
        if (fsNames.has(root)) report(node, "filesystem access is not journaled", IN_STEP);
        else if (netNames.has(root)) report(node, "network access is not journaled", IN_STEP);
      }
      return;
    }
    if (ts.isPropertyAccessExpression(node)) {
      const text = node.getText(sf).replace(/^globalThis\./, "");
      if (text === "process.env") {
        report(node, "process.env can differ between runs", "pass the value as an argument, or read it inside yield* ctx.step(fn)");
        return;
      }
      if (contextName && (text === `${contextName}.retryAttempt` || text === `${contextName}.attempt`)) {
        report(
          node,
          `${text} is worker-local and can change after replacement`,
          "telemetry only; use a journaled value for replay decisions",
        );
      }
    }
  }

  function rootIdentifier(expr: ts.Expression): string | undefined {
    let current: ts.Expression = expr;
    while (ts.isPropertyAccessExpression(current)) current = current.expression;
    return ts.isIdentifier(current) ? current.text : undefined;
  }
}

const SOURCE_FILE = /\.(ts|tsx|mts|cts|js|jsx|mjs|cjs)$/;
const SKIPPED_DIRS = new Set(["node_modules", "dist", ".git"]);

export function collectFiles(path: string): string[] {
  const stat = statSync(path);
  if (stat.isFile()) return [path];
  const out: string[] = [];
  for (const entry of readdirSync(path)) {
    if (SKIPPED_DIRS.has(entry)) continue;
    const full = join(path, entry);
    if (statSync(full).isDirectory()) out.push(...collectFiles(full));
    else if (SOURCE_FILE.test(entry) && !entry.endsWith(".d.ts")) out.push(full);
  }
  return out;
}

export function lintPaths(paths: string[]): LintFinding[] {
  return paths.flatMap(collectFiles).flatMap((file) => lintSource(file, readFileSync(file, "utf8")));
}

export function formatFinding(f: LintFinding): string {
  return `${f.file}:${f.line}:${f.column} warning ${f.message}; use ${f.replacement}`;
}
