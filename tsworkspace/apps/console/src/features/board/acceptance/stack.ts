export interface Person {
  subject: string;
  // The id Board must derive for this person from the issuer, the subject and the tenant.
  principal: string;
}

// The services the Rust side of the check started, and who may do what in them.
export interface Stack {
  issuer: string;
  console: string;
  // The Console that takes API tokens. Its name exists only in this suite, where it means this host.
  hosted: string;
  proxied: string;
  ingress: { client: string; callback: string };
  // Tokens a script holds for the member: one meant for this API, and one the issuer signed for a different one.
  apiTokens: { member: string; misaddressed: string };
  people: { owner: Person; member: Person; visitor: Person };
  sandbox: { gateway: string; key: string; agent: string };
  // Where to say which run the stand-in worker process holds.
  worker: string;
}

// The run a worker process answers Board's probes with.
export interface HeldRun {
  epoch: number;
  holder: string;
  session: string;
  machine: string;
  agent: string;
  terminal: string;
  instance: string;
}

// Has the stand-in worker hold `run` from now on, or die and leave its record on the task behind.
export async function setWorker({ worker }: Stack, run: HeldRun | null) {
  const response = await fetch(worker, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(run),
  });
  if (!response.ok) throw new Error(`the stand-in worker answered ${response.status}`);
}

export function acceptanceStack(): Stack {
  const description = process.env.TROGONAI_BOARD_ACCEPTANCE_STACK;
  if (!description)
    throw new Error('Run this suite with `mise run check:console-board`, which starts the services it needs.');
  return JSON.parse(description) as Stack;
}
