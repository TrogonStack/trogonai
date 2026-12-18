// Run from tsworkspace/packages/proto so the smoke uses its generated client and pinned dependencies.
import assert from "node:assert/strict";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { createRequire } from "node:module";
import { readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const require = createRequire(resolve("package.json"));
const { create, fromBinary, toBinary } = require("@bufbuild/protobuf");
const { anyPack, anyUnpack, timestampFromDate } = require("@bufbuild/protobuf/wkt");
const { connect, headers, Match } = require("@nats-io/transport-node");
const { createJiti } = require("jiti");
const jiti = createJiti(resolve("package.json"));
const api = await jiti.import("@trogonai/proto");
const { ScheduleOccurrenceRecordedSchema } = await jiti.import(
  "./src/gen/trogonai/scheduler/schedules/v1/schedule_occurrence_recorded_pb.ts",
);

const { ScheduleResumedSchema } = await jiti.import(
  "./src/gen/trogonai/scheduler/schedules/v1/schedule_resumed_pb.ts",
);

const [app, provider, digest, port, comparisonFile, routeFile] = process.argv.slice(2);
const pin = routeFile ? JSON.parse(await readFile(routeFile, "utf8")).pin : undefined;
if (routeFile) {
  assert.ok(pin && !process.env.REPORT_REHEARSAL_PORT);
  assert.equal(pin.project, process.env.REPORT_PROJECT);
  assert.equal(pin.incarnation, process.env.REPORT_INCARNATION);
  assert.match(pin.artifact, /^[a-f0-9]{64}$/);
}
const routePort = process.env.REPORT_REHEARSAL_PORT;
const hash = (data) => createHash("sha256").update(data).digest("hex");
const server = process.env.NATS_URL;
assert.match(server, /^nats:\/\/127\.0\.0\.1:\d+$/);
assert.match(app, /^report[a-f0-9]{12}$/);
assert.match(provider, /^(kubernetes|wasmcloud)$/);
assert.match(digest, /^[a-f0-9]{64}$/);
const nc = await connect({ servers: server, reconnect: false });
try {
  assert.equal(nc.info.server_name, `verification-live-${app}`);
  const prefix = `t3code.scheduler.v1.agent.${app}`;
  const owner = createHash("sha256").update(`agent:${app}`).digest("hex").slice(0, 16);
  const scheduleId = owner + randomBytes(8).toString("hex");
  const rpc = async (method, schema, input, response) => {
    const h = headers();
    h.set("Content-Type", "application/protobuf");
    const reply = await nc.request(`${prefix}.${method}`, toBinary(schema, create(schema, input)), {
      headers: h,
      timeout: pin ? 20000 : 5000,
    });
    assert.equal(reply.headers?.get("Nats-Service-Error-Code", Match.IgnoreCase) || "", "");
    return fromBinary(response, reply.data);
  };
  if (pin) {
    // Wait only on the read endpoint. Never retry a possibly committed command.
    const h = headers();
    h.set("Content-Type", "application/protobuf");
    const deadline = Date.now() + 120000;
    while (true) {
      try {
        const response = await nc.request(
          `${prefix}.ScheduleQueryService.ListSchedules`,
          new Uint8Array(),
          {
            headers: h,
            timeout: 1000,
          },
        );
        assert.equal(response.headers?.get("Nats-Service-Error-Code", Match.IgnoreCase) || "", "");
        break;
      } catch (error) {
        if (Date.now() >= deadline) throw error;
        await delay(500);
      }
    }
  }
  // A cold Wasmtime instance must finish before the native owner receives the same bytes.
  // Keep the comparison read-only and never retry a possibly committed schedule.
  const comparisonTimeout = 60000;
  const due = new Date(Date.now() + (routePort ? comparisonTimeout + 20000 : pin ? 50000 : 4500));
  const at = timestampFromDate(due);
  const subject = `t3code.due.v1.agent.${app}.${provider}`;
  const content = new TextEncoder().encode(`report.v1/${provider}/${digest}`);
  const command = create(api.CreateScheduleSchema, {
    scheduleId,
    status: { kind: { case: pin ? "paused" : "scheduled", value: {} } },
    schedule: { kind: { case: "at", value: { at } }, catchupWindow: { seconds: 60n } },
    delivery: { kind: { case: "natsMessage", value: { subject } } },
    message: { content: { contentType: "text/plain", data: content } },
  });
  const request = { commandId: randomUUID(), command: anyPack(api.CreateScheduleSchema, command) };
  let comparison;
  if (routePort) {
    assert.match(routePort, /^[1-9][0-9]{0,4}$/);
    const origin = `http://127.0.0.1:${routePort}`;
    const snapshot = await fetch(`${origin}/api/project`, {
      redirect: "error",
      signal: AbortSignal.timeout(10000),
    });
    assert.equal(snapshot.status, 200);
    const { project, incarnation, mode } = await snapshot.json();
    assert.equal(mode, "rehearsal");
    if (process.env.REPORT_INCARNATION) {
      assert.equal(project, process.env.REPORT_PROJECT);
      assert.equal(incarnation, process.env.REPORT_INCARNATION);
    }
    const decision = await fetch(`${origin}/api/rehearsal/decide`, {
      method: "POST",
      redirect: "error",
      signal: AbortSignal.timeout(comparisonTimeout),
      headers: {
        Origin: origin,
        "Content-Type": "application/json",
        "X-Verification-Action": "review",
      },
      body: JSON.stringify({
        project,
        incarnation,
        schedule_id: scheduleId,
        command: Buffer.from(request.command.value).toString("base64"),
      }),
    });
    assert.equal(decision.status, 200, "A routed rehearsal component is required");
    comparison = await decision.json();
    assert.equal(comparison.schedule_id, scheduleId);
    assert.equal(comparison.command_digest, hash(request.command.value));
    assert.ok(due.getTime() > Date.now() + 5000, "Too late to send the reviewed command");
  }
  const accepted = await rpc(
    "DeciderService.Decide",
    api.DecideRequestSchema,
    request,
    api.DecideResponseSchema,
  );
  assert.equal(accepted.events.length, 1);
  if (comparison) {
    assert.equal(
      comparison.event_digest,
      hash(accepted.events[0].event.value),
      "Native Scheduler and routed Wasm produced different event bytes",
    );
    await writeFile(comparisonFile, JSON.stringify(comparison), { flag: "wx", mode: 0o600 });
  }
  const event = anyUnpack(accepted.events[0].event, api.ScheduleCreatedSchema);
  assert.equal(event.scheduleId, scheduleId);
  assert.equal(event.delivery.kind.value.subject, subject);
  assert.equal(Buffer.from(event.message.content.data).equals(content), true);
  assert.equal(accepted.streamPosition > 0n, true);
  let lastPosition = Number(accepted.streamPosition);
  if (pin) {
    const verifyAppend = async (response, type) => {
      const seq = Number(response.streamPosition);
      assert.ok(Number.isSafeInteger(seq));
      const source = await nc.request(
        "$JS.API.STREAM.MSG.GET.SCHEDULER_EVENTS",
        JSON.stringify({ seq }),
      );
      const recorded = source.json().message;
      assert.equal(recorded.seq, seq);
      assert.equal(recorded.subject, `scheduler.schedules.events.${scheduleId}`);
      const lines = Buffer.from(recorded.hdrs, "base64").toString().split("\r\n");
      const header = (name) => {
        const prefix = name.toLowerCase() + ": ";
        const values = lines.filter((line) => line.toLowerCase().startsWith(prefix));
        assert.equal(values.length, 1);
        return values[0].slice(prefix.length);
      };
      assert.equal(header("Trogon-Header-scheduler-wasm-sha256"), pin.artifact);
      assert.equal(header("Trogon-Event-Type"), type.typeName);
      assert.equal(
        hash(Buffer.from(recorded.data, "base64")),
        hash(response.events[0].event.value),
      );
    };
    await verifyAppend(accepted, api.ScheduleCreatedSchema);
    assert.equal(event.status.kind.case, "paused");
    const command = anyPack(
      api.ResumeScheduleSchema,
      create(api.ResumeScheduleSchema, { scheduleId }),
    );
    const resumed = await rpc(
      "DeciderService.Decide",
      api.DecideRequestSchema,
      { commandId: randomUUID(), command, expectedRevision: accepted.streamPosition },
      api.DecideResponseSchema,
    );
    assert.equal(resumed.events.length, 1);
    assert.equal(anyUnpack(resumed.events[0].event, ScheduleResumedSchema).scheduleId, scheduleId);
    assert.ok(resumed.streamPosition > accepted.streamPosition);
    await verifyAppend(resumed, ScheduleResumedSchema);
    lastPosition = Number(resumed.streamPosition);
    const evidence = {
      schedule_id: scheduleId,
      artifact: pin.artifact,
      deployment: pin.deployment,
      generation: pin.generation,
      position: pin.position,
      command_digest: hash(command.value),
      event_digest: hash(resumed.events[0].event.value),
      routed: true,
    };
    await writeFile(comparisonFile, JSON.stringify(evidence), { flag: "wx", mode: 0o600 });
  }
  await delay(Math.max(0, due.getTime() - Date.now()));
  let delivered = false;
  for (let attempt = 0; attempt < 90; attempt++) {
    await delay(200);
    const { schedule } = await rpc(
      "ScheduleQueryService.GetSchedule",
      api.GetScheduleRequestSchema,
      { scheduleId },
      api.GetScheduleResponseSchema,
    );
    if (!schedule?.completed) continue;
    assert.deepEqual(schedule.lastOccurrenceAt, at);
    const sourceSubject = `scheduler.schedules.events.${scheduleId}`;
    // The scheduler may arm a timer first. Its event shares the occurrence's
    // leading protobuf fields, so verify the envelope type before decoding.
    let position = lastPosition + 1;
    let message;
    for (let index = 0; index < 4; index++) {
      const lookup = { seq: position, next_by_subj: sourceSubject };
      const source = await nc.request(
        "$JS.API.STREAM.MSG.GET.SCHEDULER_EVENTS",
        JSON.stringify(lookup),
      );
      const candidate = source.json().message;
      assert.equal(candidate.subject, sourceSubject);
      assert.ok(candidate.seq >= position);
      const types = Buffer.from(candidate.hdrs, "base64")
        .toString()
        .split("\r\n")
        .filter((line) => /^Trogon-Event-Type:/i.test(line));
      assert.equal(types.length, 1);
      if (types[0].split(": ")[1] === ScheduleOccurrenceRecordedSchema.typeName) {
        message = candidate;
        break;
      }
      position = candidate.seq + 1;
    }
    assert.ok(message, "Missing ScheduleOccurrenceRecorded");
    const occurrence = fromBinary(
      ScheduleOccurrenceRecordedSchema,
      Buffer.from(message.data, "base64"),
    );
    assert.equal(occurrence.scheduleId, scheduleId);
    assert.equal(occurrence.occurrenceSequence, 1n);
    assert.equal(occurrence.expired ?? false, false);
    assert.deepEqual(occurrence.occurrenceAt, at);
    delivered = true;
    process.stdout.write(
      JSON.stringify({
        schedule_id: scheduleId,
        due_at: due.toISOString().replace(".000Z", "Z"),
        source_sequence: message.seq,
        provider,
        image_digest: digest,
        registry_port: Number(port),
      }),
    );
    break;
  }
  assert.equal(delivered, true, "Scheduler did not record a timely occurrence");
} finally {
  await nc.close();
}
