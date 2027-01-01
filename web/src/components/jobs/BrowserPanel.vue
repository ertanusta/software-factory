<script setup lang="ts">
// App running in the slot: if the slot is running, shows its address as a single tab.
import { computed, ref } from 'vue'
import { ExternalLink, Globe, RotateCw } from 'lucide-vue-next'
import { t } from '@/i18n'
import type { SlotView } from '@/api'
import { Button } from '@/components/ui/button'

const props = defineProps<{ slot: SlotView | null }>()
const url = computed(() => props.slot?.app?.url ?? null)
const reloadKey = ref(0)
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <template v-if="slot && url">
      <!-- Tab -->
      <div class="flex items-end gap-0.5 border-b bg-muted/40 px-2 pt-1.5">
        <span class="mr-1 mb-1.5 grid size-5 shrink-0 place-items-center rounded bg-primary font-mono text-[10px] font-semibold text-primary-foreground">{{ slot.id.slice(0, 2) }}</span>
        <span class="flex h-7 max-w-44 min-w-0 items-center gap-1.5 rounded-t-md bg-background px-2.5 text-xs text-foreground shadow-xs">
          <Globe class="size-3 shrink-0" /><span class="truncate">localhost:{{ slot.app?.port }}</span>
        </span>
      </div>

      <!-- Address bar -->
      <div class="flex items-center gap-1 border-b px-2 py-1">
        <Button variant="ghost" size="icon-sm" class="size-6" :aria-label="t('jobs.browserReload')" @click="reloadKey++"><RotateCw class="size-3.5" /></Button>
        <div class="flex h-6 min-w-0 flex-1 items-center rounded-md bg-muted px-2 font-mono text-[11px] text-muted-foreground">
          <span class="truncate">{{ url }}</span>
        </div>
        <Button as="a" :href="url" target="_blank" rel="noopener" variant="ghost" size="icon-sm" class="size-6" :aria-label="t('jobs.browserOpenNew')"><ExternalLink class="size-3.5" /></Button>
      </div>

      <iframe :key="reloadKey" :src="url" class="min-h-0 w-full flex-1 bg-background" :title="slot.name" />
    </template>

    <div v-else class="grid flex-1 place-items-center p-6 text-center">
      <div class="max-w-xs">
        <Globe class="mx-auto size-6 text-muted-foreground/50" />
        <p class="mt-2 text-[13px] text-muted-foreground">{{ t('jobs.browserEmpty') }}</p>
        <p class="mt-1 text-[11px] text-muted-foreground/80">{{ t('jobs.browserNote') }}</p>
      </div>
    </div>
  </div>
</template>
