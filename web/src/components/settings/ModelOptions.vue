<script setup lang="ts">
// Model <select> options: current models, then the "Previous versions" group.
import { computed } from 'vue'
import { t } from '@/i18n'
import { findModel, modelCatalog } from '@/lib/models'

defineProps<{ current?: string }>()
const main = computed(() => modelCatalog.models.filter(m => !m.legacy))
const legacy = computed(() => modelCatalog.models.filter(m => m.legacy))
</script>

<template>
  <option v-for="m in main" :key="m.id" :value="m.id" class="bg-popover">{{ m.label }}{{ m.isNew ? ` · ${t('models.new')}` : '' }}</option>
  <optgroup v-if="legacy.length" :label="t('models.legacy')" class="bg-popover">
    <option v-for="m in legacy" :key="m.id" :value="m.id">{{ m.label }}</option>
  </optgroup>
  <!-- Don't lose a saved model that isn't in the list -->
  <option v-if="current && !findModel(current)" :value="current" class="bg-popover">{{ current }}</option>
</template>
