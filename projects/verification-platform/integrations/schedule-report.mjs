// Run from tsworkspace/packages/proto so the smoke uses its generated client and pinned dependencies.
import assert from "node:assert/strict";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { createRequire } from "node:module";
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

const [app, provider, digest, port] = process.argv.slice(2);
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
      timeout: 5000,
    });
    assert.equal(reply.headers?.get("Nats-Service-Error-Code", Match.IgnoreCase) || "", "");
    return fromBinary(response, reply.data);
  };
  const due = new Date(Date.now() + 4500);
  const at = timestampFromDate(due);
  const subject = `t3code.due.v1.agent.${app}.${provider}`;
  const content = new TextEncoder().encode(`report.v1/${provider}/${digest}`);
  const command = create(api.CreateScheduleSchema, {
    scheduleId,
    status: { kind: { case: "scheduled", value: {} } },
    schedule: { kind: { case: "at", value: { at } }, catchupWindow: { seconds: 60n } },
    delivery: { kind: { case: "natsMessage", value: { subject } } },
    message: { content: { contentType: "text/plain", data: content } },
  });
  const request = { commandId: randomUUID(), command: anyPack(api.CreateScheduleSchema, command) };
  const accepted = await rpc(
    "DeciderService.Decide",
    api.DecideRequestSchema,
    request,
    api.DecideResponseSchema,
  );
  assert.equal(accepted.events.length, 1);
  const event = anyUnpack(accepted.events[0].event, api.ScheduleCreatedSchema);
  assert.equal(event.scheduleId, scheduleId);
  assert.equal(event.delivery.kind.value.subject, subject);
  assert.equal(Buffer.from(event.message.content.data).equals(content), true);
  assert.equal(accepted.streamPosition > 0n, true);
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
    let position = Number(accepted.streamPosition) + 1;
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
