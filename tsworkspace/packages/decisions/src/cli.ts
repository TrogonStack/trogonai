#!/usr/bin/env node
import { readFileSync } from 'node:fs';

import { verifyDecision } from './verify.ts';

const [command, file, publicKey, ...extra] = process.argv.slice(2);
if (command !== 'verify' || !file || !publicKey || extra.length) {
  console.error('Usage: trogonai-decisions verify <evidence.json> <trusted-public-key>');
  process.exitCode = 2;
} else {
  try {
    const evidence = new TextDecoder('utf-8', { fatal: true }).decode(readFileSync(file));
    verifyDecision(JSON.parse(evidence), publicKey);
    console.log('Gateway signature and request and output digests verified.');
  } catch {
    console.error('Decision verification failed.');
    process.exitCode = 1;
  }
}
