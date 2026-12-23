import { readFileSync } from 'node:fs';

export interface Person {
  subject: string;
  // The id Board must derive for this person from the issuer, the subject and the tenant.
  principal: string;
}

// The services the Rust side of the check started, and who may do what in them.
export interface Stack {
  issuer: string;
  board: string;
  console: string;
  proxied: string;
  ingress: { client: string; callback: string };
  people: { owner: Person; member: Person; visitor: Person };
  sandbox: { gateway: string; keyFile: string; agent: string };
}

export function acceptanceStack(): Stack {
  const path = process.env.TROGONAI_BOARD_ACCEPTANCE_STACK;
  if (!path) throw new Error('Run this suite with `mise run check:console-board`, which starts the services it needs.');
  return JSON.parse(readFileSync(path, 'utf8')) as Stack;
}
