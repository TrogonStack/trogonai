<script setup lang="ts">
import { computed } from "vue";
import { useData } from "vitepress";
import Icon from "./Icon.vue";
import { formatDay, parseReleaseNote } from "./releaseNote";

const { page, frontmatter } = useData();

const release = computed(() => parseReleaseNote(page.value.relativePath, page.value.relativePath, frontmatter.value.release));
</script>

<template>
  <div class="release-header">
    <span class="release-header__tag">
      <Icon name="tag" :size="15" />
      {{ release.tag }}
    </span>
    <time :datetime="release.date">{{ formatDay(release.date) }}</time>
    <div class="release-header__links">
      <a :href="release.githubUrl">GitHub release</a>
      <a :href="release.markdownUrl">Markdown</a>
    </div>
  </div>
</template>

<style scoped>
.release-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px 20px;
  margin: 12px 0 24px;
  color: var(--vp-c-text-2);
  font-size: 14px;
  line-height: 1.6;
}

.release-header__tag {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  color: var(--vp-c-text-1);
  font-family: var(--vp-font-family-mono);
  font-size: 13px;
  overflow-wrap: anywhere;
}

.release-header__links {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 16px;
}

.release-header__links a {
  color: var(--vp-c-text-1);
  text-decoration-color: var(--vp-c-text-3);
  text-underline-offset: 4px;
}

.release-header__links a:is(:hover, :focus-visible) {
  text-decoration-color: currentColor;
}
</style>
