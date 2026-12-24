<script setup lang="ts">
import { withBase } from "vitepress";
import Icon from "./Icon.vue";
import { PRODUCT_STATUS_LABELS, type ProductStatus } from "./productStatus";

defineProps<{ status: ProductStatus }>();
</script>

<template>
  <header class="sandbox-hero">
    <div class="intro">
      <div class="context">
        <a :href="withBase('/product/')">Products</a>
        <span aria-hidden="true">/</span>
        <span>{{ PRODUCT_STATUS_LABELS[status] }}</span>
      </div>
      <h1>Sandbox</h1>
      <p>Give an agent a workspace to run code, change files and hand back the result.</p>
      <div class="actions">
        <a class="start" :href="withBase('/get-started/sandbox/first-sandbox-lease')">
          Run your first lease <Icon name="arrow-right" :size="16" />
        </a>
        <a class="explore" href="#providers">Browse providers</a>
      </div>
    </div>

    <div class="illustration" aria-hidden="true">
      <div class="object">
        <div class="contact"></div>
        <div class="tray-front"><i class="power-light"></i></div>
        <div class="tray-right"><i class="vents"></i></div>
        <div class="tray-top plane">
          <div class="tray-bed"><i class="socket"></i></div>
        </div>
        <div class="shell-back"></div>
        <div class="shell-far"></div>
        <div class="sheet-under plane"></div>
        <div class="sheet plane">
          <i class="fold"></i>
          <span class="source-mark">&lt;/&gt;</span>
          <i class="source-rule"></i>
          <div class="source-lines"><i></i><i></i><i></i><i></i></div>
        </div>
        <div class="shell-front"></div>
        <div class="shell-right"></div>
        <div class="shell-lid plane"><i class="lid-inset"></i></div>
      </div>
    </div>
  </header>
</template>

<style scoped>
.sandbox-hero {
  --hero-ink: #24232c;
  --hero-secondary: #53515d;
  --hero-iris: #5739ba;
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.1fr);
  align-items: center;
  column-gap: clamp(16px, 3vw, 50px);
  padding-block: clamp(28px, 3.6vw, 54px);
}
.dark .sandbox-hero {
  --hero-ink: #f5f0e7;
  --hero-secondary: #c8c2c8;
  --hero-iris: #baa6ff;
}
.intro { min-width: 0; }
.context, .actions, .start { display: flex; align-items: center; }
.context {
  gap: 10px;
  color: var(--hero-secondary);
  font-size: 13px;
  line-height: 20px;
}
.context a { color: inherit; text-decoration: none; }
.context a:hover { text-decoration: underline; text-underline-offset: 3px; }
.context > [aria-hidden] { opacity: .5; }
.sandbox-hero h1 {
  margin: 16px 0 19px -.055em;
  color: var(--hero-ink);
  font: 650 clamp(76px, 9.5vw, 120px)/.95 var(--vp-font-family-base);
  letter-spacing: -.068em;
}
.intro p {
  margin: 0;
  max-width: 32ch;
  color: var(--hero-secondary);
  font-size: clamp(19px, 1.85vw, 25px);
  line-height: 1.45;
  letter-spacing: -.024em;
  text-wrap: pretty;
}
.actions { gap: 14px 23px; flex-wrap: wrap; margin-top: 26px; }
.actions a { font-size: 14px; font-weight: 620; }
.actions .start {
  width: fit-content;
  gap: 12px;
  padding: 12px 17px;
  border-radius: 7px;
  background: #5535bb;
  color: #fff;
  text-decoration: none;
  line-height: 20px;
}
.actions .start:hover { background: #422798; }
.dark .actions .start { background: #ab8ffb; color: #211a31; }
.dark .actions .start:hover { background: #bda7ff; }
.actions .explore {
  padding-block: 8px;
  color: var(--hero-ink);
  text-decoration: underline;
  text-decoration-color: color-mix(in srgb, var(--hero-ink) 34%, transparent);
  text-underline-offset: 5px;
}
.actions .explore:hover { color: var(--hero-iris); text-decoration-color: currentColor; }
.sandbox-hero a:focus-visible { outline: 2px solid var(--hero-iris); outline-offset: 4px; }

.illustration {
  position: relative;
  container-type: inline-size;
  width: 100%;
  max-width: 560px;
  justify-self: end;
  aspect-ratio: 100 / 76;
}
.object {
  position: absolute;
  inset: 0;
  font-size: 1cqw;
  pointer-events: none;
}
.object > div { position: absolute; transform-origin: 0 0; }
.plane { transform: matrix(.95, .39, -.76, .5, 0, 0); }
.contact {
  left: 24%;
  bottom: 4%;
  width: 57%;
  height: 18%;
  border-radius: 50%;
  background: #31284056;
  filter: blur(2.5em);
  transform: rotate(4deg);
}
.tray-top, .shell-lid { left: 39em; width: 52em; height: 40em; }
.tray-top {
  top: 29em;
  background: linear-gradient(120deg, #60636c, #41444d 49%, #383a44);
  box-shadow: inset 0 0 0 .22em #85868d;
}
.tray-bed {
  position: absolute;
  inset: 2.4em;
  border: .24em solid #252831;
  border-radius: 1.6em;
  background: linear-gradient(150deg, #23252c, #45464e);
  box-shadow: inset .5em 1em 1.4em #17171b80, 0 .26em #85828c;
}
.socket {
  position: absolute;
  inset: 6em 7em;
  border: .28em solid #686771;
  border-radius: 1em;
  box-shadow: inset .5em .8em 2em #161620b3;
}
.tray-front, .shell-front {
  left: 8.6em;
  width: 52em;
  transform: matrix(.95, .39, 0, 1, 0, 0);
}
.tray-right, .shell-right {
  left: 88.4em;
  width: 40em;
  transform: matrix(-.76, .5, 0, 1, 0, 0);
}
.tray-front {
  top: 49em;
  height: 5.3em;
  background: linear-gradient(#45454d, #272831 92%, #191a22);
  box-shadow: inset 0 .26em #8a8993;
}
.tray-right {
  top: 49.28em;
  height: 5.3em;
  background: linear-gradient(#282932, #1c1d23);
  box-shadow: inset 0 .19em #72727b;
}
.power-light {
  position: absolute;
  left: 5em;
  top: 2.25em;
  width: 3.3em;
  height: .65em;
  background: #b8a5ff;
  border-radius: 1em;
  box-shadow: 0 0 1.2em #a48df977;
}
.vents {
  position: absolute;
  left: 5em;
  top: 1.4em;
  width: 16em;
  height: 2em;
  background: repeating-linear-gradient(90deg, #15151c 0 1em, transparent 1em 1.65em);
}
.shell-back, .shell-far, .shell-front, .shell-right {
  height: 11em;
  box-shadow: inset 0 0 0 .21em #7558cb;
}
.shell-back {
  left: 39em;
  top: 5.3em;
  width: 52em;
  transform: matrix(.95, .39, 0, 1, 0, 0);
  background: linear-gradient(165deg, #6342d97d, #a386fa48);
}
.shell-far {
  left: 39em;
  top: 5.3em;
  width: 40em;
  transform: matrix(-.76, .5, 0, 1, 0, 0);
  background: linear-gradient(125deg, #9574e49e, #a58cec42);
}
.sheet, .sheet-under {
  left: 43em;
  width: 32em;
  height: 27em;
  clip-path: polygon(0 0, 81% 0, 100% 23%, 100% 100%, 0 100%);
}
.sheet-under { top: 24em; background: #9e9793; }
.sheet {
  top: 23em;
  background: linear-gradient(120deg, #fffdf1, #f1e8d1);
  box-shadow: inset 0 0 0 .25em #fff9e8;
}
.fold {
  position: absolute;
  top: 0;
  right: 0;
  width: 19%;
  height: 23%;
  background: linear-gradient(44deg, #d2c6b0, #fcf5e3);
  box-shadow: -.28em .3em .4em #9c8d7766;
}
.source-mark {
  position: absolute;
  left: .72em;
  top: .02em;
  color: #3d3546;
  font: 750 5em/1.6 var(--vp-font-family-mono);
  letter-spacing: -.12em;
}
.source-rule, .source-lines { position: absolute; left: 3.7em; right: 4em; }
.source-rule { top: 8em; height: .35em; background: #b9aba4; }
.source-lines { top: 11em; display: grid; gap: 1.65em; }
.source-lines i { display: block; height: 1em; width: 83%; background: #756777; }
.source-lines i:nth-child(2) { margin-left: 2.5em; width: 58%; background: #907aba; }
.source-lines i:nth-child(3) { margin-left: 2.5em; width: 78%; }
.source-lines i:last-child { width: 46%; background: #a393a2; }
.shell-front {
  top: 25.3em;
  background: linear-gradient(100deg, #8560fdb8, #a086ff70 45%, #8460ebab);
  box-shadow: inset 0 .35em #c9b5fb, inset 0 -.55em #7650d1;
}
.shell-right {
  top: 25.58em;
  background: linear-gradient(95deg, #7751ddad, #8063db75);
  box-shadow: inset 0 .35em #bdabf1, inset 0 -.55em #6444bd;
}
.shell-lid {
  top: 5.1em;
  background: linear-gradient(125deg, #ede7ff5e, #bea6fc50 40%, #e8dfff69 69%, #c6b5fb70);
  border: .3em solid #9877e6;
  box-shadow: inset 0 0 0 .45em #f5edff95;
}
.lid-inset {
  position: absolute;
  inset: 2em;
  border: .19em solid #997be38c;
}
.dark .contact { background: #000b; }
@media (max-width: 760px) {
  .sandbox-hero { column-gap: 0; }
  .sandbox-hero h1 { font-size: clamp(68px, 10.5vw, 86px); }
  .intro p { font-size: 18px; }
}
@media (max-width: 620px) {
  .sandbox-hero { grid-template-columns: minmax(0, 1fr); gap: 8px; padding-block: 30px 16px; }
  .sandbox-hero h1 { font-size: clamp(68px, 15vw, 88px); }
  .intro p { max-width: 34ch; }
  .illustration { justify-self: center; max-width: 350px; }
}
</style>
