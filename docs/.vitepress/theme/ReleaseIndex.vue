<script setup lang="ts">
import { computed } from "vue";
import { withBase } from "vitepress";
import Icon from "./Icon.vue";
import { data as releases } from "./releases.data";
import { formatDay, groupReleases } from "./releaseNote";

const groups = computed(() => groupReleases(releases));
const shortDate = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short", timeZone: "UTC" });
</script>

<template>
  <div class="release-index">
    <p v-if="groups.length === 0">
      No versioned releases are published yet. <a :href="withBase('/releases/unreleased')">View unreleased changes</a>.
    </p>
    <section v-for="group in groups" :key="group.id">
      <h2 :id="group.id" tabindex="-1">
        {{ group.label }}
        <a class="header-anchor" :href="`#${group.id}`" :aria-label="`Permalink to ${group.label}`">&ZeroWidthSpace;</a>
      </h2>
      <ul class="release-list" role="list">
        <li v-for="release in group.releases" :key="release.tag">
          <a class="release-row" :href="withBase(release.url)">
            <time :datetime="release.date" :aria-label="formatDay(release.date)">
              {{ shortDate.format(new Date(release.date)) }}
              <span v-if="group.id === 'earlier-releases'">{{ release.date.slice(0, 4) }}</span>
            </time>
            <span class="release-row__title">
              {{ release.title }}
              <span v-if="release.aka" class="release-row__alias">{{ release.aka }}</span>
            </span>
            <Icon name="arrow-right" :size="18" />
            <span class="release-row__summary">{{ release.summary }}</span>
          </a>
        </li>
      </ul>
    </section>
  </div>
</template>

<style scoped>
.release-index {
  container-type: inline-size;
}

.release-index h2 {
  margin: 32px 0 0;
  padding: 0 0 12px;
  border-top: 0;
  border-bottom: 1px solid var(--vp-c-divider);
  font-size: 20px;
  line-height: 28px;
}

.release-index .header-anchor {
  top: 0;
}

.release-list,
.release-list li {
  list-style: none;
  margin: 0;
  padding: 0;
}

.release-list li + li {
  border-top: 1px solid var(--vp-c-divider);
}

.release-row {
  display: grid;
  grid-template-columns: 72px minmax(0, 1fr) auto;
  align-items: baseline;
  gap: 6px 16px;
  padding: 20px 0;
  color: var(--vp-c-text-1);
  text-decoration: none;
  font-weight: 400;
  overflow-wrap: anywhere;
}

.release-row time,
.release-row__alias {
  color: var(--vp-c-text-2);
  font-size: 14px;
  font-weight: 400;
}

.release-row time {
  font-variant-numeric: tabular-nums;
}

.release-row__title {
  font-size: 17px;
  line-height: 24px;
  letter-spacing: -0.015em;
  font-weight: 600;
}

.release-row__alias {
  display: inline-block;
  margin-inline-start: 6px;
  letter-spacing: normal;
}

.release-row .icon {
  align-self: center;
  color: var(--vp-c-text-2);
}

.release-row__summary {
  grid-column: 2;
  color: var(--vp-c-text-2);
  font-size: 15px;
  line-height: 1.55;
}

.release-row:is(:hover, :focus-visible) :is(.release-row__title, .icon) {
  color: var(--vp-c-brand-1);
}

.release-row:focus-visible {
  outline: 2px solid var(--vp-c-brand-1);
  outline-offset: 4px;
}

@container (max-width: 480px) {
  .release-row {
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 4px 12px;
    padding: 16px 0;
  }

  .release-row time,
  .release-row__summary {
    grid-column: 1 / -1;
  }
}
</style>
