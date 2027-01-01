<script setup lang="ts">
// Error of a distillation record: translated summary + expandable raw detail (server text is English)
import type { MemoryQueueItem } from '@/api'
import { t } from '@/i18n'

const props = defineProps<{ item: Pick<MemoryQueueItem, 'state' | 'lastError' | 'errorKind'> }>()
</script>

<template>
  <div class="min-w-0 flex-1 text-[11px] break-words" :class="props.item.state === 'failed' ? 'text-red-600 dark:text-red-400' : 'text-muted-foreground'">
    <p>{{ t(`memory.errors.${props.item.errorKind ?? 'unknown'}`) }}</p>
    <details v-if="props.item.lastError" class="text-muted-foreground">
      <summary class="cursor-pointer select-none text-[10px]">{{ t('memory.errors.details') }}</summary>
      <pre class="mt-0.5 font-mono text-[10px] whitespace-pre-wrap">{{ props.item.lastError }}</pre>
    </details>
  </div>
</template>
