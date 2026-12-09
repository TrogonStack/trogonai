<script setup lang="ts">
import { withBase } from "vitepress";
import Icon from "./Icon.vue";
import { PRODUCT_STATUS_LABELS, type ProductStatus } from "./productStatus";

defineProps<{ status: ProductStatus }>();
</script>

<template>
  <header class="masthead">
    <div class="intro">
      <div class="context">
        <a :href="withBase('/product/')">Products</a>
        <span aria-hidden="true">/</span>
        <span class="maturity">{{ PRODUCT_STATUS_LABELS[status] }}</span>
      </div>
      <h1>Trogon Board</h1>
      <p>A shared issue workspace for people and agents. Hand off a check, follow the worker’s reply, and decide what ships.</p>
      <a class="guide" :href="withBase('/get-started/board/first-worker-handoff')">
        Run your first handoff <Icon name="arrow-right" :size="15" />
      </a>
    </div>
    <div class="art" aria-hidden="true">
      <div class="art-grid"></div>
      <div class="deck">
        <div class="plate tracing"></div>
        <div class="plate foundation"></div>
        <div class="plate glass"></div>
        <div class="plate surface">
          <div v-for="count in [2, 3, 1]" :key="count" class="rail">
            <i></i><b v-for="index in count" :key="index"></b>
          </div>
        </div>
      </div>
    </div>
  </header>
</template>

<style scoped>
.masthead {
  display: grid;
  grid-template-columns: minmax(0, 1.18fr) minmax(0, 1fr);
  align-items: center;
  gap: clamp(24px, 5vw, 84px);
  padding-block: clamp(26px, 3vw, 44px) clamp(24px, 2.5vw, 34px);
}
.intro { position: relative; z-index: 1; }
.context, .guide { display: inline-flex; align-items: center; gap: 12px; }
.context { font-size: 13px; line-height: 20px; color: var(--vp-c-text-2); }
.context > span[aria-hidden] { color: var(--vp-c-text-3); }
.context a:hover { color: var(--vp-c-brand-1); }
.maturity {
  padding: 2px 10px;
  border-radius: 999px;
  background: var(--vp-c-brand-soft);
  color: color-mix(in srgb, var(--vp-c-brand-1) 55%, var(--vp-c-text-1));
  font-weight: 600;
}
h1 { margin: 15px 0 13px; font-size: clamp(56px, 5.8vw, 86px); line-height: .99; letter-spacing: -.065em; font-weight: 660; }
p { max-width: 520px; font-size: clamp(16px, 1.4vw, 19px); line-height: 1.48; color: var(--vp-c-text-2); }
.guide { margin-top: 19px; gap: 8px; color: #6340cc; font-weight: 620; font-size: 14px; }
.dark .guide { color: #c7b8ff; }
.guide:hover { text-decoration: underline; text-underline-offset: 4px; }
.art {
  height: 210px;
  isolation: isolate;
  position: relative;
  display: grid;
  place-items: center;
  background: radial-gradient(ellipse closest-side at 54% 61%, #b9a3fc38, transparent 100%);
}
.art-grid {
  position: absolute;
  inset: -12px -4px;
  background-image: radial-gradient(circle, #8a79af58 1px, transparent 1.2px);
  background-size: 12px 12px;
  mask-image: radial-gradient(ellipse, #000 22%, transparent 72%);
}
.deck { width: 212px; height: 152px; position: relative; transform: translateY(-10px) rotateX(49deg) rotateZ(-33deg); transform-style: preserve-3d; }
.plate { position: absolute; inset: 0; border-radius: 16px; }
.tracing { inset: -16px; transform: translateZ(-53px); border: 1px dashed #8a79af88; }
.foundation {
  transform: translateZ(-44px);
  background: linear-gradient(125deg, #72638b 0%, #a291c0 54%, #675485);
  border: 1px solid #ac9bbf;
  box-shadow: -1px 1px #59496f, -2px 3px #59496f, -12px 17px 25px #37285834;
}
.glass {
  transform: translateZ(-22px);
  background: linear-gradient(120deg, #e5dcffdd 10%, #bba6fbd4 62%, #9583bae8);
  border: 1px solid #f5efff;
  box-shadow: -1px 1px #a794cc, -2px 3px #9981bc;
}
.surface {
  display: grid; grid-template-columns: repeat(3, 1fr); gap: 9px; padding: 15px;
  background: linear-gradient(140deg, #b6a2ff 0%, #9677f7 40%, #7153cc 85%, #6345bb);
  border: 1px solid #d4c4ff;
  box-shadow: inset 0 0 0 2px #ffffff24, -1px 1px #795ac4, -2px 3px #7751c8, -3px 5px #6242a4, -5px 9px 9px #422b6b32;
}
.rail { display: flex; flex-direction: column; gap: 7px; padding: 7px 6px; border: 1px solid #ded0ff42; border-radius: 6px; background: #52359d35; }
.rail i { height: 3px; margin-bottom: 3px; width: 41%; background: #ece4ffbd; border-radius: 3px; }
.rail b { height: 20px; border-radius: 4px; background: linear-gradient(140deg, #e9e1ff, #c3b2df); box-shadow: inset 0 1px #fcfaff, -1px 2px 2px #54358a6b; }
.rail:nth-child(2) b { background: linear-gradient(140deg, #d6c6fc, #bc9ee4); }
.rail:last-child b { background: linear-gradient(140deg, #d7f8e9, #8ad0bc); }
@media (max-width: 760px) {
  .masthead { grid-template-columns: minmax(0, 1fr) 145px; gap: 4px; }
  .deck { scale: .68; }
  .art { height: 180px; }
}
@media (max-width: 570px) {
  .masthead { display: block; position: relative; }
  .art { position: absolute; right: 0; top: 2px; width: 78px; height: 62px; pointer-events: none; grid-template-columns: 1fr; }
  .art-grid { inset: 0 -3px; background-size: 7px 7px; }
  .deck { position: absolute; scale: .25; }
  h1 { font-size: clamp(50px, 11vw, 64px); }
}
</style>
