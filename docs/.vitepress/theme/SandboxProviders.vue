<script setup lang="ts">
import { computed, ref, type ObjectDirective } from "vue";
import { withBase } from "vitepress";
import Icon from "./Icon.vue";
import { data as providers, type Environment } from "./sandboxProviders.data";

const filters: (Environment | "All providers")[] = ["All providers", "Provider APIs", "Infrastructure", "Embedded & test"];
const selected = ref<(typeof filters)[number]>("All providers");
const query = ref("");
const directory = [...providers].sort((left, right) => left.name.localeCompare(right.name, "en"));
const visible = computed(() => {
  const term = query.value.trim().toLowerCase();
  return directory.filter((provider) =>
    (selected.value === "All providers" || selected.value === provider.environment) &&
    [provider.name, provider.kind, provider.summary].some((field) => field.toLowerCase().includes(term))
  );
});

const vLoadedMark: ObjectDirective<HTMLImageElement> = {
  mounted(image) {
    const update = () => image.toggleAttribute("data-loaded", image.complete && image.naturalWidth > 0);
    image.onload = update;
    image.onerror = update;
    update();
  },
};
</script>

<template>
  <div class="providers">
    <div class="directory-tools">
      <div class="provider-filters" role="group" aria-label="Filter providers by execution environment">
        <button
          v-for="filter in filters"
          :key="filter"
          type="button"
          :aria-pressed="selected === filter"
          @click="selected = filter"
        >{{ filter }}</button>
      </div>
      <label class="provider-search">
        <Icon name="search" :size="16" />
        <input v-model="query" type="search" aria-label="Search providers" placeholder="Search providers" />
      </label>
    </div>

    <span class="sr-only" role="status">{{ visible.length }} providers shown</span>
    <ul v-if="visible.length" class="provider-grid">
      <li v-for="provider in visible" :key="provider.kind">
        <component
          :is="provider.mark ? 'a' : 'span'"
          class="provider-mark"
          :href="provider.mark?.website"
          :aria-label="provider.mark ? 'Visit ' + (provider.mark.owner ?? provider.name) : undefined"
        >
          <Icon :name="provider.icon" :size="21" />
          <img
            v-if="provider.mark"
            v-loaded-mark
            :src="provider.mark.src"
            alt=""
            width="36"
            height="36"
            loading="lazy"
            referrerpolicy="no-referrer"
          />
        </component>
        <a class="provider-entry" :href="withBase(provider.guide ?? '/reference/sandbox-providers#' + provider.kind)">
          <span class="provider-copy">
            <strong>{{ provider.name }}</strong>
            <small v-if="provider.status">{{ provider.status }}</small>
            <span class="provider-summary">{{ provider.summary }}</span>
          </span>
          <Icon class="provider-arrow" name="arrow-right" :size="15" />
        </a>
      </li>
    </ul>
    <div v-else class="empty">
      <p>No matching providers.</p>
      <button type="button" @click="selected = 'All providers'; query = ''">Reset filters</button>
    </div>
  </div>
</template>

<style scoped>
.providers {
  --accent: #6240c3;
  color: var(--vp-c-text-1);
  container-type: inline-size;
}
.dark .providers { --accent: #bca6ff; }
.directory-tools, .provider-filters, .provider-search, .provider-entry, .empty {
  display: flex;
  align-items: center;
}
.directory-tools { justify-content: space-between; flex-wrap: wrap; gap: 12px 24px; margin-bottom: 14px; }
.provider-filters { flex-wrap: wrap; gap: 2px 4px; }
.provider-filters button {
  min-height: 36px;
  padding: 6px 10px;
  border-radius: 5px;
  color: var(--vp-c-text-2);
  font-size: 13px;
  font-weight: 550;
}
.provider-filters button:hover { color: var(--vp-c-text-1); background: var(--vp-c-default-soft); }
.provider-filters button[aria-pressed="true"] { background: var(--vp-c-brand-soft); color: var(--accent); }
.provider-search {
  gap: 8px;
  min-width: 0;
  padding: 7px 10px;
  border: 1px solid var(--vp-c-divider);
  border-radius: 5px;
  color: var(--vp-c-text-2);
  font-size: 13px;
}
.provider-search input { width: 15ch; min-width: 0; color: var(--vp-c-text-1); }
.provider-search input::placeholder { color: var(--vp-c-text-2); opacity: 1; }
.provider-search:focus-within, .providers button:focus-visible, .providers a:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
.provider-search input:focus { outline: none; }
.provider-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0 clamp(24px, 4vw, 54px);
  margin: 0;
  padding: 0;
  list-style: none;
}
.provider-grid li {
  display: grid;
  grid-template-columns: 36px minmax(0, 1fr);
  align-items: start;
  column-gap: 14px;
  border-top: 1px solid var(--vp-c-divider);
  margin: 0;
}
.provider-mark {
  position: relative;
  display: grid;
  place-items: center;
  width: 36px;
  height: 36px;
  margin-top: 16px;
  overflow: hidden;
  border: 1px solid var(--vp-c-divider);
  border-radius: 8px;
  color: var(--vp-c-text-2);
}
.provider-mark img {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  padding: 5px;
  object-fit: contain;
  background: white;
  opacity: 0;
}
.provider-mark img[data-loaded] { opacity: 1; }
.provider-mark[href]:hover { border-color: var(--accent); }
.provider-entry {
  align-self: stretch;
  justify-content: space-between;
  gap: 12px;
  padding: 14px 4px 14px 0;
  color: inherit;
  text-decoration: none;
}
.provider-entry:hover strong, .provider-entry:focus-visible strong { color: var(--accent); }
.provider-copy { min-width: 0; }
.provider-copy strong { font-size: 15px; font-weight: 640; line-height: 1.4; }
.provider-copy small { margin-left: 7px; color: var(--vp-c-text-2); font-size: 11px; }
.provider-summary { display: block; margin-top: 3px; color: var(--vp-c-text-2); font-size: 13px; line-height: 1.5; }
.provider-arrow { color: var(--vp-c-text-2); }
.provider-entry:hover .provider-arrow, .provider-entry:focus-visible .provider-arrow { color: var(--accent); }
.empty { gap: 12px; border-top: 1px solid var(--vp-c-divider); padding-top: 20px; font-size: 14px; }
.empty p { margin: 0; }
.empty button { color: var(--accent); text-decoration: underline; text-underline-offset: 3px; }
.sr-only { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
@container (max-width: 640px) {
  .provider-grid { grid-template-columns: 1fr; }
  .directory-tools { align-items: start; flex-direction: column; }
  .provider-search { width: 100%; }
  .provider-search input { flex: 1; }
}
</style>
