#!/usr/bin/env node

import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const resolve = createRequire(
  new URL("../../../tsworkspace/packages/proto/package.json", import.meta.url),
).resolve;

function reportFailure(stage, code) {
  return { kind: "runtime_error", stage, code, violations: [] };
}

function isObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function isRequest(value) {
  return (
    isObject(value) &&
    typeof value.descriptorSetBase64 === "string" &&
    value.descriptorSetBase64.length > 0 &&
    Array.isArray(value.cases) &&
    value.cases.every(
      (item) =>
        isObject(item) &&
        typeof item.type === "string" &&
        item.type.length > 0 &&
        Object.hasOwn(item, "payload"),
    )
  );
}

function decodeDescriptor(value) {
  const bytes = Buffer.from(value, "base64");
  if (bytes.length === 0 || bytes.toString("base64") !== value) {
    throw new Error("Invalid descriptor encoding");
  }
  return bytes;
}

function violationReport(violation, violationToProto, toJson) {
  const pathKinds = new Set(["field", "extension", "oneof", "list_sub", "map_sub"]);
  if (
    typeof violation.ruleId !== "string" ||
    violation.ruleId.length === 0 ||
    typeof violation.message !== "string" ||
    !Array.isArray(violation.field) ||
    !violation.field.every((part) => isObject(part) && pathKinds.has(part.kind))
  ) {
    throw new Error("Unsupported violation");
  }
  const [message, schema] = violationToProto(violation);
  const json = toJson(schema, message);
  const fieldPath = json.field?.elements ?? [];
  if (!Array.isArray(fieldPath)) throw new Error("Unsupported field path");
  return {
    ruleId: violation.ruleId,
    fieldPath,
    message: violation.message,
  };
}

function validateCase(item, registry, validator, sdk) {
  const schema = registry.getMessage(item.type);
  if (!schema) return reportFailure("lookup", "unknown-message-type");

  let message;
  try {
    message = sdk.fromJson(schema, item.payload, { registry });
  } catch {
    return { kind: "parse_error", violations: [] };
  }

  let result;
  try {
    result = validator.validate(schema, message);
  } catch {
    return reportFailure("validation", "validator-threw");
  }
  if (result.kind === "valid") return { kind: "valid", violations: [] };
  if (result.kind === "error") {
    if (result.error instanceof sdk.CompilationError) {
      return reportFailure("compilation", "rule-compilation-failed");
    }
    if (result.error instanceof sdk.RuntimeError) {
      return reportFailure("evaluation", "rule-evaluation-failed");
    }
    return reportFailure("validation", "unknown-validator-error");
  }
  if (
    result.kind !== "invalid" ||
    !Array.isArray(result.violations) ||
    result.violations.length === 0
  ) {
    return reportFailure("validation", "unknown-validator-result");
  }
  try {
    return {
      kind: "invalid",
      violations: result.violations.map((violation) =>
        violationReport(violation, sdk.violationToProto, sdk.toJson),
      ),
    };
  } catch {
    return reportFailure("report", "unsupported-violation");
  }
}

let stage = "request";
try {
  const request = JSON.parse(readFileSync(0, "utf8"));
  if (!isRequest(request)) throw new Error("Invalid validation request");

  stage = "dependencies";
  const protobuf = await import(pathToFileURL(resolve("@bufbuild/protobuf")).href);
  const { FileDescriptorSetSchema } = await import(
    pathToFileURL(resolve("@bufbuild/protobuf/wkt")).href
  );
  const protovalidate = await import(pathToFileURL(resolve("@bufbuild/protovalidate")).href);

  stage = "descriptor";
  // Binary descriptors retain custom options before a registry exists. Parsing
  // descriptor JSON without those extension types can discard validation rules.
  const descriptorSet = protobuf.fromBinary(
    FileDescriptorSetSchema,
    decodeDescriptor(request.descriptorSetBase64),
  );
  if (descriptorSet.file.length === 0) throw new Error("Missing descriptor files");
  const registry = protobuf.createFileRegistry(descriptorSet);
  const validator = protovalidate.createValidator({ registry });

  stage = "worker";
  const sdk = { ...protobuf, ...protovalidate };
  const results = request.cases.map((item) => validateCase(item, registry, validator, sdk));

  stage = "report";
  process.stdout.write(`${JSON.stringify({ results })}\n`);
} catch {
  process.stdout.write(
    `${JSON.stringify({ results: [], error: reportFailure(stage, "worker-failed") })}\n`,
  );
  process.exitCode = 1;
}
