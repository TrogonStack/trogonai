---
title: Board
description: Explore a release workspace for people and agents. Try an issue handoff, inspect a worker's result, and move the issue into review.
layout: page
sidebar: false
aside: false
product:
  name: Board
  tagline: Track issues, hand work to an agent, and review the result in one thread.
  order: 9
  status: public_preview
  icon: layout-list
  color: "#2563EB"
---

<script setup>
import BoardShowcaseHero from '../.vitepress/theme/BoardShowcaseHero.vue'
import BoardWorkspace from '../.vitepress/theme/BoardWorkspace.vue'
import Icon from '../.vitepress/theme/Icon.vue'
</script>

<main class="board-showcase">

<BoardShowcaseHero :status="$frontmatter.product.status" />

<BoardWorkspace />

<section class="handbook" aria-labelledby="handoff-heading">

<div>

## How a handoff works {#handoff-heading}

A release engineer queues **Verify the upgrade guide**. The worker checks for
rollback instructions and posts its finding on the issue. A reviewer can
read the original question, inspect the result, and decide whether the guide
is ready to ship.

</div>

<dl class="handoff-contract">
  <div>
    <dt><Icon name="message-square" :size="17" /> Issue thread</dt>
    <dd>The request, replies, and versioned artifacts stay together. Link a blocking issue when another part of the release depends on the answer.</dd>
  </div>
  <div>
    <dt><Icon name="terminal" :size="17" /> Worker claim</dt>
    <dd>An agent claims a ready task through the CLI, MCP, or API and renews its lease while it works. Only the current claim can complete the task.</dd>
  </div>
  <div>
    <dt><Icon name="git-pull-request" :size="17" /> Review</dt>
    <dd>A completed check can leave the issue in Todo. The reviewer reads the evidence and moves the issue when the team is ready.</dd>
  </div>
</dl>

</section>

<section class="board-guides" aria-label="Board guides">

- [Run Board for a tenant](../how-to/board/run-for-a-tenant.md)
- [Explore the architecture](../architecture/board.md)
- [Connect existing clients](../how-to/board/protocol-compatibility.md)

</section>
</main>

<style scoped>
.board-showcase {
  width: min(1184px, calc(100% - clamp(32px, 8vw, 128px)));
  margin-inline: auto;
  color: var(--vp-c-text-1);
  padding-bottom: 72px;
}
.handbook {
  display: grid;
  grid-template-columns: minmax(0, .9fr) minmax(0, 1fr);
  align-items: start;
  gap: clamp(28px, 6vw, 90px);
  padding-block: clamp(42px, 5.5vw, 76px) 36px;
}
.handbook h2 { margin: 0 0 16px; font-size: clamp(28px, 2.6vw, 38px); font-weight: 640; letter-spacing: -.048em; line-height: 1.15; }
.handbook h2 :deep(.header-anchor) { display: none; }
.handbook p { margin: 0; color: var(--vp-c-text-2); font-size: 16px; line-height: 1.65; }
.handbook strong { font-weight: 620; color: var(--vp-c-text-1); }
.handoff-contract { display: grid; gap: 18px; margin: 0; }
.handoff-contract dt { display: flex; align-items: center; gap: 9px; font-size: 14px; font-weight: 650; }
.handoff-contract dt :deep(svg) { color: var(--vp-c-brand-1); }
.handoff-contract dd { margin: 3px 0 0 26px; color: var(--vp-c-text-2); font-size: 14px; line-height: 1.55; }
.board-guides { padding-top: 18px; border-top: 1px solid var(--vp-c-divider); }
.board-guides ul { margin: 0; padding: 0; list-style: none; display: flex; flex-wrap: wrap; gap: 10px 28px; }
.board-guides a { color: var(--vp-c-text-1); font-size: 14px; font-weight: 570; text-decoration: underline; text-underline-offset: 4px; text-decoration-color: var(--vp-c-divider); }
.board-guides a:hover { color: var(--vp-c-brand-1); }
@media (max-width: 740px) {
  .handbook { grid-template-columns: 1fr; }
}
</style>
