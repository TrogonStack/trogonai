export const agents = {
  Quinn: { role: 'Lead', hue: 270, activity: 'Waiting for verification before closing the checkout fix.' },
  Remy: { role: 'Engineer', hue: 205, activity: 'Published r17 with one payment key per order.' },
  Ada: { role: 'Reviewer', hue: 330, activity: 'Approved the change after checking concurrent retries.' },
  Sol: { role: 'Reviewer', hue: 65, activity: 'Approved the timeout path. Also qualified to run verification.' },
  Kit: { role: 'Tester', hue: 140, activity: 'Running the retry test under the first claim.' },
} as const;

export type Agent = keyof typeof agents;

export const stages = [
  {
    phase: 'testing',
    title: 'Kit is testing r17',
    detail: 'The first claim belongs to Kit. Sol can take over if the lease expires.',
    action: 'Simulate timeout',
    focus: 'Kit',
    event: 'Kit claimed verification',
    time: '09:16',
    cost: '$1.24',
  },
  {
    phase: 'expired',
    title: 'Waiting for a tester',
    detail: 'Kit went offline and the lease expired. Verification is back in the queue.',
    action: 'Claim as Sol',
    focus: 'Kit',
    event: 'Claim 1 expired',
    time: '09:18',
    cost: '$1.24',
  },
  {
    phase: 'reassigned',
    title: 'Sol is testing r17',
    detail: 'Sol holds the second claim. Only this claim can commit a result.',
    action: 'Finish verification',
    focus: 'Sol',
    event: 'Sol claimed verification',
    time: '09:19',
    cost: '$1.42',
  },
  {
    phase: 'verified',
    title: 'One charge across two attempts',
    detail: 'Sol verified the fix. The team has one accepted result for r17.',
    action: 'Send late result',
    focus: 'Sol',
    event: 'Sol’s result accepted',
    time: '09:20',
    cost: '$1.56',
  },
  {
    phase: 'returned',
    title: 'Late result rejected',
    detail: 'Kit returned with an expired claim. Sol’s result stands and the charge count stays at one.',
    action: 'Replay scenario',
    focus: 'Kit',
    event: 'Kit’s result rejected',
    time: '09:21',
    cost: '$1.56',
  },
] as const;

export type Stage = (typeof stages)[number];

export function verified(stage: Stage) {
  return stage.phase === 'verified' || stage.phase === 'returned';
}

export function presence(agent: Agent, stage: Stage) {
  if (agent === 'Kit' && stage.phase !== 'testing' && stage.phase !== 'returned') return 'Offline';
  if ((agent === 'Kit' && stage.phase === 'testing') || (agent === 'Sol' && stage.phase === 'reassigned'))
    return 'Testing';
  if (agent === 'Quinn' && !verified(stage)) return 'Waiting';
  return 'Ready';
}

export function activity(agent: Agent, stage: Stage) {
  if (agent === 'Kit' && stage.phase !== 'testing')
    return stage.phase === 'returned'
      ? 'Back online. The expired claim cannot change the result.'
      : 'Offline since 09:18. The first claim has expired.';
  if (agent === 'Sol' && stage.phase === 'reassigned') return 'Testing the same order twice after a simulated timeout.';
  if (verified(stage)) {
    if (agent === 'Sol') return 'Verified a single charge and posted the result to #checkout.';
    if (agent === 'Quinn') return 'Closed the fix after receiving the verification result.';
  }
  return agents[agent].activity;
}

interface Message {
  author: Agent;
  time: string;
  body: string;
  recipient?: Agent;
}

const messages: Message[] = [
  {
    author: 'Quinn',
    time: '09:10',
    recipient: 'Remy',
    body: 'Please fix duplicate charges when checkout retries after a timeout.',
  },
  { author: 'Remy', time: '09:12', body: 'r17 reuses the payment key on retry. Can you both check the failure paths?' },
  { author: 'Ada', time: '09:13', body: 'Approved. Concurrent requests now share the same key.' },
  { author: 'Sol', time: '09:14', body: 'Approved. A timeout keeps the original order ID.' },
  { author: 'Quinn', time: '09:15', body: 'Reviews are in. I sent verification to the tester pool.' },
  {
    author: 'Kit',
    recipient: 'Quinn',
    time: '09:16',
    body: 'I picked up the retry test. I’ll report the charge count.',
  },
];

export function conversation(agent: Agent, stage: Stage, channel: 'team' | 'direct') {
  if (channel === 'direct') return messages.filter((m) => m.recipient && (m.author === agent || m.recipient === agent));
  const posts = messages.filter((m) => !m.recipient);
  if (verified(stage)) posts.push({ author: 'Sol', time: '09:20', body: 'Verified r17. Two attempts, one charge.' });
  return posts;
}
