<script setup lang="ts">
// Provider mark: colored letter badge instead of the brand logo
import { computed } from 'vue'
import type { Provider } from '@/api'
import { providerMeta } from '@/lib/providers'

const props = defineProps<{ provider: Provider; size?: 'sm' | 'md' }>()
const meta = computed(() => providerMeta(props.provider))
</script>

<template>
  <span
    class="grid shrink-0 place-items-center rounded-md font-mono font-semibold tracking-tight"
    :class="[meta.color, size === 'sm' ? 'size-5 text-[9px]' : 'size-7 text-[10px]']"
    aria-hidden="true"
  >{{ meta.mark }}</span>
</template>
