<script setup lang="ts">
import { withBase } from "vitepress";

const layers = [
  {
    id: "model-and-decide",
    name: "Trogon Atlas",
    description: "Model commands, events, and workflows.",
    href: "https://github.com/TrogonStack/atlas",
    tone: "design",
  },
  {
    id: "decider",
    name: "Trogon Decider",
    description: "Decide which events a command produces.",
    href: "/architecture/decider",
    tone: "decision",
  },
  {
    id: "execute",
    name: "Wasmtime",
    description: "Run Decider logic in WebAssembly.",
    href: "/architecture/decider#the-wasm-path",
    tone: "decision",
  },
  {
    id: "messaging-and-storage",
    name: "NATS JetStream",
    description: "Store events for Decider and Sandbox.",
    href: "https://docs.nats.io/nats-concepts/jetstream",
    tone: "events",
  },
  {
    id: "sandbox",
    name: "TrogonAI Sandbox",
    description: "Lease isolated environments for agent workloads.",
    href: "/product/sandbox",
    tone: "execution",
  },
  {
    id: "wasmcloud",
    name: "wasmCloud",
    description: "Host WASI components as Sandbox workloads.",
    href: "/architecture/sandbox/wasmcloud-provider",
    tone: "execution",
  },
  {
    id: "deploy",
    name: "Kubernetes",
    description: "Run Sandbox leases as Jobs and Pods.",
    href: "/reference/sandbox-providers#k8s_micro_vm",
    tone: "execution",
  },
  {
    id: "observability",
    name: "OpenTelemetry",
    description: "Export traces, metrics, and logs over OTLP.",
    href: "/architecture/opentelemetry-transport-context",
    tone: "observe",
  },
];
</script>

<template>
  <section class="stack-overview" aria-labelledby="trogonai-stack-title">
    <h1 id="trogonai-stack-title" class="stack-overview__title">The TrogonAI stack</h1>

    <ol class="stack-overview__tower" role="list">
      <li
        v-for="(layer, index) in layers"
        :key="layer.id"
        class="stack-overview__layer"
        :class="`stack-overview__layer--${layer.tone}`"
        :style="{ '--layer-order': layers.length - index }"
      >
        <a
          :href="withBase(layer.href)"
          class="stack-overview__link"
          :aria-labelledby="layer.id"
          :aria-describedby="`${layer.id}-description`"
        >
          <span class="stack-overview__slab" aria-hidden="true">
            <span class="stack-overview__shell"></span>
            <span class="stack-overview__top"></span>
            <span class="stack-overview__front"></span>
            <span class="stack-overview__side"></span>
          </span>

          <span class="stack-overview__leader" aria-hidden="true"></span>

          <div class="stack-overview__label">
            <h2 :id="layer.id" class="stack-overview__name">{{ layer.name }}</h2>
            <p :id="`${layer.id}-description`" class="stack-overview__description">
              {{ layer.description }}
            </p>
          </div>
        </a>
      </li>
    </ol>
  </section>
</template>

<style scoped>
.stack-overview {
  container-type: inline-size;
  color: var(--stack-ink);
  color-scheme: light;
}

.dark .stack-overview {
  color-scheme: dark;
}

.stack-overview__title {
  margin: 0;
  padding-block: clamp(0.75rem, 3cqw, 2rem) clamp(0.875rem, 2.5cqw, 1.5rem);
  border-bottom: 1px solid var(--stack-rule);
  color: inherit;
  font-family: "Iowan Old Style", Georgia, serif;
  font-size: clamp(2rem, 6.45cqw, 4.25rem);
  font-weight: 400;
  line-height: 1.04;
  letter-spacing: -0.052em;
}

.stack-overview__tower {
  display: grid;
  max-width: 52rem;
  padding: 1.35rem 0;
  margin: 0 auto;
  list-style: none;
}

.stack-overview__layer {
  position: relative;
  z-index: var(--layer-order);
  margin: 0;
}

.stack-overview__layer--decision {
  --slab-top: light-dark(#e1eadc, #526e5e);
  --slab-top-shade: light-dark(#ceddcb, #3f594b);
  --slab-front: light-dark(#abc3aa, #30493c);
  --slab-side: light-dark(#7b9c81, #253e33);
  --slab-edge: light-dark(#6a8975, #708a76);
}

.stack-overview__layer--design {
  --slab-top: light-dark(#f1eddf, #6b6955);
  --slab-top-shade: light-dark(#e9e4d3, #5b5a4b);
  --slab-front: light-dark(#d9d3ba, #4b493d);
  --slab-side: light-dark(#aaa58d, #37382f);
  --slab-edge: light-dark(#8f927d, #8c8d76);
}

.stack-overview__layer--events {
  --slab-top: light-dark(#9eb7a1, #7e9e89);
  --slab-top-shade: light-dark(#85a88f, #617f6d);
  --slab-front: light-dark(#638972, #476553);
  --slab-side: light-dark(#395e4a, #345343);
  --slab-edge: light-dark(#385947, #9cb3a4);
}

.stack-overview__layer--execution {
  --slab-top: light-dark(#e2e9e4, #586e64);
  --slab-top-shade: light-dark(#cfdfd5, #465b53);
  --slab-front: light-dark(#a9c2b6, #3b5048);
  --slab-side: light-dark(#779587, #2c443a);
  --slab-edge: light-dark(#618576, #789486);
}

.stack-overview__layer--observe {
  --slab-top: light-dark(#efdfc3, #776549);
  --slab-top-shade: light-dark(#e6d2b2, #695a43);
  --slab-front: light-dark(#d1b48d, #564b39);
  --slab-side: light-dark(#a48763, #41362b);
  --slab-edge: light-dark(#9a7c5b, #a78a67);
}

.stack-overview__layer:is(:hover, :focus-within) {
  z-index: 10;
}

.stack-overview__link {
  display: grid;
  grid-template-columns: minmax(0, 1.03fr) clamp(1rem, 5cqw, 2.5rem) minmax(0, 1fr);
  align-items: center;
  min-height: clamp(3.625rem, 7.5cqw, 4.125rem);
  color: var(--stack-ink);
  text-decoration: none;
}

.stack-overview__link:is(:hover, :focus-visible) {
  color: var(--stack-accent);
  text-decoration: none;
}

.stack-overview__link:focus-visible {
  outline: 2px solid var(--stack-accent);
  outline-offset: 3px;
}

.stack-overview__slab {
  position: relative;
  justify-self: end;
  width: min(100%, 19rem);
  margin-block: -0.9375rem;
  aspect-ratio: 3.35;
  filter: drop-shadow(0 2px 1px light-dark(#162b221a, #0003));
}

.stack-overview__slab > span {
  position: absolute;
  inset: 0;
  display: block;
}

.stack-overview__shell {
  background: var(--slab-edge);
  clip-path: polygon(0 40%, 50% 0, 100% 40%, 100% 58%, 50% 100%, 0 58%);
}

.stack-overview__top {
  background: linear-gradient(155deg, var(--slab-top), var(--slab-top-shade));
  clip-path: polygon(0.6% 40%, 50% 1.5%, 99.4% 40%, 50% 80.2%);
}

.stack-overview__front {
  background: var(--slab-front);
  clip-path: polygon(0.4% 41.2%, 49.8% 81.8%, 49.8% 98.5%, 0.4% 57.4%);
}

.stack-overview__side {
  background: var(--slab-side);
  clip-path: polygon(50.2% 81.8%, 99.6% 41.2%, 99.6% 57.4%, 50.2% 98.5%);
}

.stack-overview__leader {
  position: relative;
  height: 1px;
  background: var(--slab-edge);
}

.stack-overview__leader::after {
  position: absolute;
  top: -1px;
  right: 0;
  width: 3px;
  height: 3px;
  border-radius: 50%;
  background: inherit;
  content: "";
}

.stack-overview__link:is(:hover, :focus-visible) .stack-overview__leader {
  background: var(--stack-accent);
}

.stack-overview__label {
  min-width: 0;
  padding-left: clamp(0.4375rem, 1.6cqw, 0.875rem);
}

.stack-overview__name {
  margin: 0;
  padding: 0;
  border: 0;
  color: inherit;
  font-size: clamp(1rem, 3.1cqw, 1.4375rem);
  font-weight: 680;
  line-height: 1.12;
  letter-spacing: -0.032em;
  overflow-wrap: anywhere;
}

.stack-overview__link:is(:hover, :focus-visible) .stack-overview__name {
  text-decoration: underline;
  text-decoration-thickness: 1px;
  text-underline-offset: 0.16em;
}

.stack-overview__description {
  max-width: 38ch;
  margin: 0.1875rem 0 0;
  color: var(--stack-muted);
  font-size: clamp(0.75rem, 1.9cqw, 0.875rem);
  line-height: 1.35;
}

@container (max-width: 30rem) {
  .stack-overview__tower {
    padding-block: 0.75rem;
  }

  .stack-overview__link {
    grid-template-columns: minmax(0, 0.78fr) clamp(0.75rem, 4cqw, 1.25rem) minmax(0, 1fr);
    padding-block: 0.25rem;
  }
}

@media (prefers-reduced-motion: no-preference) {
  .stack-overview__slab {
    animation: stack-assemble 580ms cubic-bezier(0.2, 0.72, 0.3, 1) calc(38ms * (var(--layer-order) - 1)) backwards;
    transition: transform 190ms ease-out, filter 190ms ease-out;
  }

  .stack-overview__leader {
    transition: background-color 190ms ease-out;
  }

  .stack-overview__link:is(:hover, :focus-visible) .stack-overview__slab {
    transform: translate(0.1875rem, -0.375rem);
    filter: drop-shadow(0 5px 3px light-dark(#162b2236, #0006)) saturate(1.12);
  }

  @keyframes stack-assemble {
    from {
      opacity: 0.3;
      translate: -0.85rem 1rem;
    }

    76% {
      translate: 0 -0.125rem;
    }

    to {
      opacity: 1;
      translate: 0 0;
    }
  }
}
</style>
