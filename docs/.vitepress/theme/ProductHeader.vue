<script setup lang="ts">
import { computed } from "vue";
import { useData } from "vitepress";
import BrandTile from "./BrandTile.vue";
import { data as areas } from "./product.data";
import { PRODUCT_STATUS_LABELS } from "./productStatus";

const { page } = useData();

const area = computed(() => {
  const url = `/${page.value.relativePath.replace(/(index)?\.md$/, "")}`;
  return areas.find((candidate) => candidate.url === url);
});
</script>

<template>
  <div v-if="area" class="product-header">
    <BrandTile :name="area.name" :color="area.color" :icon-stroke="area.iconStroke" :size="64" />
    <div>
      <h1>
        {{ area.name }}
        <span :class="['product-header__status', `is-${area.status}`]">{{ PRODUCT_STATUS_LABELS[area.status] }}</span>
      </h1>
      <p>{{ area.tagline }}</p>
    </div>
  </div>
</template>

<style scoped>
.product-header {
  display: flex;
  align-items: center;
  gap: 20px;
  margin-bottom: 8px;
}

.product-header h1 {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 12px;
  margin: 0;
}

.product-header p {
  margin: 4px 0 0;
  color: var(--vp-c-text-2);
}

.product-header__status {
  white-space: nowrap;
  padding: 4px 12px;
  border-radius: 999px;
  background: var(--vp-c-bg-soft);
  color: var(--vp-c-text-1);
  font-size: 13px;
  font-weight: 500;
  letter-spacing: normal;
  line-height: 1.4;
}

.product-header__status.is-public_preview,
.product-header__status.is-private_preview {
  background: var(--vp-c-brand-soft);
  color: var(--vp-c-brand-1);
}

.product-header__status.is-in_progress {
  background: color-mix(in srgb, #f59e0b 16%, transparent);
  color: color-mix(in srgb, #f59e0b 70%, var(--vp-c-text-1));
}

.product-header__status.is-deprecated,
.product-header__status.is-planned {
  color: var(--vp-c-text-3);
}
</style>
