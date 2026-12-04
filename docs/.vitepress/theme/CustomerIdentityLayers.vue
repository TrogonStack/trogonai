<script setup lang="ts">
import { ref } from "vue";
import Icon from "./Icon.vue";

type Mode = "request" | "revoke";

const props = withDefaults(defineProps<{ mode?: Mode }>(), { mode: "request" });
const paused = ref(false);

const layers = [
  {
    id: "edge",
    step: 1,
    title: "Edge and pre-auth",
    goal: "Stop automated abuse before a credential is evaluated.",
    nodes: [
      { icon: "globe", name: "CDN and WAF", note: "Rate limits per IP, network and account" },
      { icon: "bot", name: "Bot mitigation", note: "Behavioral scoring, not puzzles alone" },
      { icon: "search", name: "Leaked credentials", note: "Refuses known breached passwords" },
      { icon: "users", name: "Signup guard", note: "Fake accounts, SMS pumping, enumeration" },
    ],
  },
  {
    id: "auth",
    step: 2,
    title: "Phishing-resistant authentication",
    goal: "Prove who the customer is with origin-bound credentials.",
    nodes: [
      { icon: "fingerprint", name: "Passkeys", note: "FIDO2 and WebAuthn, bound to the origin" },
      { icon: "gauge", name: "Risk engine", note: "Steps up only on anomalous signals" },
      { icon: "rotate-ccw", name: "Account recovery", note: "As strong as sign-in, no phishable fallback" },
    ],
  },
  {
    id: "session",
    step: 3,
    title: "Session and token hardening",
    goal: "Assume tokens leak. Keep them short, bound and server-side.",
    nodes: [
      { icon: "key-round", name: "Authorization server", note: "RFC 9700 practices, PKCE on every client" },
      { icon: "lock", name: "Backend for frontend", note: "Tokens stay server-side, cookie bound with DBSC" },
      { icon: "refresh-cw", name: "Sender-constrained tokens", note: "DPoP or mTLS, minutes long, rotating refresh" },
    ],
  },
  {
    id: "authz",
    step: 4,
    title: "Fine-grained authorization",
    goal: "Decide what the customer can reach on every request.",
    nodes: [
      { icon: "route", name: "API gateway", note: "Enforces policy, exchanges for audience-scoped tokens" },
      { icon: "network", name: "SpiceDB", note: "Permission checks against a relationship schema" },
      { icon: "git-merge", name: "Relationship sync", note: "Relationships written from domain events" },
    ],
  },
];

const evaluation = {
  title: "Continuous evaluation",
  goal: "Turn the signal into an event every enforcement point receives.",
  nodes: [
    { icon: "radio", name: "SSF and CAEP", note: "The identity provider emits a standard event" },
    { icon: "workflow", name: "Internal fan-out", note: "An event bus reaches each enforcement point" },
  ],
};

const targets = [
  { icon: "lock", layer: "L3", name: "Backend for frontend", effect: "Session ended", note: "The next browser request has no session" },
  { icon: "route", layer: "L4", name: "API gateway", effect: "Subject denied", note: "Requests for the subject are refused" },
  { icon: "boxes", layer: "", name: "Services", effect: "Token refused", note: "High-risk calls introspect instead of trusting the JWT" },
];

const steps: Record<Mode, { title: string; text: string }[]> = {
  request: [
    {
      title: "The edge filters automation",
      text: "Rate limits, bot scoring and breached-password checks run before the identity provider sees a credential.",
    },
    {
      title: "The customer signs in with a passkey",
      text: "The risk engine adds a step-up only when device, network or behavior looks unusual. Recovery holds the same bar.",
    },
    {
      title: "The backend for frontend holds the tokens",
      text: "The browser receives a device-bound session cookie. Access tokens stay short-lived and sender-constrained.",
    },
    {
      title: "The gateway asks SpiceDB",
      text: "Each request is checked against the permission schema, then forwarded with a token scoped to the target service.",
    },
    {
      title: "The service verifies its own audience",
      text: "A token minted for one service is refused by every other service.",
    },
  ],
  revoke: [
    {
      title: "A signal fires",
      text: "A password reset, a new device or a fraud alert changes what the system should trust.",
    },
    {
      title: "The identity provider emits a CAEP event",
      text: "The Shared Signals Framework delivers it to each receiving application.",
    },
    {
      title: "An internal bus fans it out",
      text: "SSF stops at the receiving application. Internal services and gateways need their own fan-out.",
    },
    {
      title: "Enforcement points act",
      text: "The backend for frontend ends the session and the gateway denies the subject. A self-contained JWT stays valid until an enforcement point refuses it.",
    },
    {
      title: "The outcome feeds back",
      text: "Confirmed fraud and false positives tune the risk engine, closing the loop.",
    },
  ],
};

const caption: Record<Mode, string> = {
  request: "Each layer assumes the one before it can fail, so a bypass at one layer still meets the next.",
  revoke: "Revocation travels through enforcement points, not through token expiry.",
};
</script>

<template>
  <figure
    class="ciam"
    :class="[props.mode, { paused }]"
    :aria-label="props.mode === 'request' ? 'Customer identity request path through each layer' : 'Customer identity revocation through continuous evaluation'"
  >
    <div class="controls">
      <span class="title">
        <Icon :name="props.mode === 'request' ? 'layers' : 'radio'" :size="15" />{{ props.mode === "request" ? "Request path" : "Revocation" }}
      </span>
      <button class="motion" type="button" @click="paused = !paused">
        <Icon :name="paused ? 'play' : 'pause'" :size="14" />{{ paused ? "Play flow" : "Pause flow" }}
      </button>
    </div>

    <div v-if="props.mode === 'request'" class="stack">
      <div class="endpoint">
        <span class="badge"><Icon name="user" :size="20" /></span>
        <strong>Customer browser or app</strong>
        <small>Holds a passkey, never a bearer token</small>
      </div>

      <template v-for="(layer, index) in layers" :key="layer.id">
        <div class="wire" :style="{ '--delay': `${index * 0.8}s` }" aria-hidden="true"><i class="line"><b class="pulse" /></i></div>
        <section class="layer">
          <header>
            <span class="step">L{{ layer.step }}</span>
            <div>
              <strong>{{ layer.title }}</strong>
              <small>{{ layer.goal }}</small>
            </div>
          </header>
          <ul>
            <li v-for="node in layer.nodes" :key="node.name">
              <span class="badge"><Icon :name="node.icon" :size="17" /></span>
              <span class="text">
                <strong>{{ node.name }}</strong>
                <small>{{ node.note }}</small>
              </span>
            </li>
          </ul>
        </section>
      </template>

      <div class="wire" style="--delay: 3.2s" aria-hidden="true"><i class="line"><b class="pulse" /></i></div>
      <div class="endpoint">
        <span class="badge"><Icon name="boxes" :size="20" /></span>
        <strong>Services and protected data</strong>
        <small>Each verifies its own audience and checks again</small>
      </div>
    </div>

    <div v-else class="stack">
      <div class="endpoint">
        <span class="badge"><Icon name="bell" :size="20" /></span>
        <strong>Risk signal</strong>
        <small>Password reset, new device or fraud alert</small>
      </div>

      <div class="wire" style="--delay: 0s" aria-hidden="true"><i class="line"><b class="pulse" /></i></div>
      <section class="layer">
        <header>
          <span class="step">L5</span>
          <div>
            <strong>{{ evaluation.title }}</strong>
            <small>{{ evaluation.goal }}</small>
          </div>
        </header>
        <ul>
          <li v-for="node in evaluation.nodes" :key="node.name">
            <span class="badge"><Icon :name="node.icon" :size="17" /></span>
            <span class="text">
              <strong>{{ node.name }}</strong>
              <small>{{ node.note }}</small>
            </span>
          </li>
        </ul>
      </section>

      <div class="fan" aria-hidden="true">
        <div v-for="target in targets" :key="target.name" class="wire" style="--delay: 0.8s"><i class="line"><b class="pulse" /></i></div>
      </div>
      <ul class="targets">
        <li v-for="target in targets" :key="target.name">
          <span class="chip"><Icon name="ban" :size="11" />{{ target.effect }}</span>
          <span class="badge"><Icon :name="target.icon" :size="17" /></span>
          <span class="text">
            <strong>{{ target.name }}<em v-if="target.layer">{{ target.layer }}</em></strong>
            <small>{{ target.note }}</small>
          </span>
        </li>
      </ul>

      <div class="wire" style="--delay: 1.6s" aria-hidden="true"><i class="line"><b class="pulse" /></i></div>
      <div class="endpoint">
        <span class="badge"><Icon name="repeat" :size="20" /></span>
        <strong>Risk engine <em>L2</em></strong>
        <small>Confirmed fraud and false positives tune future step-ups</small>
      </div>
    </div>

    <figcaption>
      <Icon :name="props.mode === 'request' ? 'layers' : 'radio'" :size="17" />
      <span>{{ caption[props.mode] }}</span>
    </figcaption>

    <ol class="steps">
      <li v-for="item in steps[props.mode]" :key="item.title">
        <strong>{{ item.title }}</strong>
        <span>{{ item.text }}</span>
      </li>
    </ol>
  </figure>
</template>

<style scoped>
.ciam {
  --flow: color-mix(in srgb, #14b8a6 70%, var(--vp-c-text-1));
  --revoke: color-mix(in srgb, #e11d48 70%, var(--vp-c-text-1));
  --tone: var(--flow);
  container-type: inline-size;
  overflow: hidden;
  margin: 20px 0;
  border: 1px solid var(--vp-c-divider);
  border-radius: 22px;
  background: var(--vp-c-bg);
}
.ciam.revoke { --tone: var(--revoke); }
.controls, .title, .motion, figcaption { display: flex; align-items: center; }
.controls { flex-wrap: wrap; justify-content: space-between; gap: 8px; padding: 12px 16px; border-bottom: 1px solid var(--vp-c-divider); background: var(--vp-c-bg-soft); }
.title { gap: 7px; color: var(--vp-c-text-1); font-size: 13px; font-weight: 650; }
.title svg, figcaption svg { color: var(--tone); }
.motion { gap: 6px; padding: 4px 9px; border: 1px solid var(--vp-c-divider); border-radius: 7px; background: var(--vp-c-bg); color: var(--vp-c-text-2); font-size: 12px; font-weight: 600; }
.motion:focus-visible { outline: 2px solid var(--vp-c-brand-1); outline-offset: 2px; }

.stack { display: grid; padding: 18px clamp(12px, 3cqi, 26px); --accent: var(--tone); }
.endpoint { display: grid; grid-template-columns: auto minmax(0, 1fr); column-gap: 10px; align-items: center; padding: 10px 14px; border: 1px solid var(--vp-c-divider); border-radius: 14px; background: var(--vp-c-bg-soft); }
.request .endpoint { --accent: var(--vp-c-brand-1); }
.endpoint .badge { grid-row: span 2; width: 36px; height: 36px; border-radius: 10px; }
.endpoint strong { color: var(--vp-c-text-1); font-size: 14px; }
.endpoint small { color: var(--vp-c-text-2); font-size: 12px; }
em { margin-left: 4px; padding: 0 5px; border-radius: 4px; color: var(--vp-c-text-2); background: var(--vp-c-default-soft); font-size: 10.5px; font-style: normal; font-weight: 650; }

.layer { padding: 12px 14px 14px; border: 1px solid var(--vp-c-divider); border-radius: 14px; background: color-mix(in srgb, var(--tone) 3%, var(--vp-c-bg)); }
.revoke .layer { border-style: dashed; border-color: color-mix(in srgb, var(--revoke) 50%, transparent); }
.layer header { display: flex; gap: 10px; align-items: flex-start; margin-bottom: 10px; line-height: 1.35; }
.layer header strong { display: block; color: var(--vp-c-text-1); font-size: 14px; }
.layer header small { display: block; color: var(--vp-c-text-2); font-size: 12px; }
.step { flex: none; padding: 2px 7px; border-radius: 6px; color: var(--vp-c-bg); background: var(--vp-c-text-1); font-size: 11px; font-weight: 700; letter-spacing: 0.02em; }
.layer ul, .targets { display: grid; grid-template-columns: repeat(auto-fit, minmax(140px, 1fr)); gap: 8px; margin: 0; padding: 0; list-style: none; }
.layer li, .targets li { position: relative; display: flex; gap: 9px; align-items: flex-start; min-width: 0; margin: 0; padding: 8px 9px; border: 1px solid var(--vp-c-divider); border-radius: 10px; background: var(--vp-c-bg); line-height: 1.35; }
.targets { grid-template-columns: repeat(3, minmax(0, 1fr)); }
.targets li { padding-top: 14px; border-color: color-mix(in srgb, var(--revoke) 60%, transparent); background: color-mix(in srgb, #e11d48 5%, var(--vp-c-bg)); }
.text { display: grid; min-width: 0; }
.text strong { color: var(--vp-c-text-1); font-size: 13px; }
.text small { color: var(--vp-c-text-2); font-size: 11.5px; }
.badge { display: grid; flex: none; place-items: center; width: 30px; height: 30px; border-radius: 9px; color: var(--accent); background: color-mix(in srgb, var(--accent) 13%, var(--vp-c-bg)); }
.chip { position: absolute; top: -9px; left: 9px; display: inline-flex; gap: 4px; align-items: center; padding: 1px 7px; border-radius: 999px; color: #fff; background: var(--revoke); font-size: 10.5px; font-weight: 650; }

.wire { position: relative; display: grid; justify-items: center; height: 26px; color: var(--tone); }
.fan { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); }
.fan .wire { height: 30px; }
.line { position: relative; display: block; width: 2px; height: 100%; border-radius: 2px; background: color-mix(in srgb, currentColor 42%, transparent); }
.line::after { position: absolute; bottom: 0; left: -2px; content: ""; width: 6px; height: 6px; border: solid currentColor; border-width: 0 1.5px 1.5px 0; transform: rotate(45deg); }
.pulse { position: absolute; left: 50%; top: 0; width: 8px; height: 8px; opacity: 0; border-radius: 50%; transform: translate(-50%, -50%); background: currentColor; box-shadow: 0 0 7px color-mix(in srgb, currentColor 65%, transparent); animation: down 4.8s linear infinite; animation-delay: var(--delay); }
@keyframes down { 0% { top: 0; opacity: 0; } 2%, 14% { opacity: 1; } 16% { top: 100%; opacity: 0; } 100% { top: 100%; opacity: 0; } }
.paused .pulse { animation-play-state: paused; }

figcaption { gap: 10px; min-height: 52px; padding: 10px 16px; border-top: 1px solid var(--vp-c-divider); color: var(--vp-c-text-2); background: var(--vp-c-bg-soft); font-size: 13px; line-height: 1.5; }
.steps { display: grid; gap: 8px; margin: 0; padding: 14px 18px 16px 38px; border-top: 1px solid var(--vp-c-divider); font-size: 13px; line-height: 1.5; }
.steps li { margin: 0; }
.steps strong { display: block; color: var(--vp-c-text-1); }
.steps span { color: var(--vp-c-text-2); }

@media (prefers-reduced-motion: reduce) { .pulse, .motion { display: none; } }
@container (max-width: 560px) {
  .targets { grid-template-columns: minmax(0, 1fr); gap: 18px; }
  .fan { grid-template-columns: minmax(0, 1fr); }
  .fan .wire:not(:first-child) { display: none; }
}
</style>
