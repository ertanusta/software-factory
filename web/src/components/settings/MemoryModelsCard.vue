<script setup lang="ts">
// Local models for memory search: status, install and progress (shared by all projects)
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { toast } from 'vue-sonner'
import { Brain, CircleCheck, LoaderCircle } from 'lucide-vue-next'
import { api, type MemoryModelsStatus } from '@/api'
import { t } from '@/i18n'
import { Button } from '@/components/ui/button'

const status = ref<MemoryModelsStatus | null>(null)
const busy = ref(false)
let poll: ReturnType<typeof setTimeout> | undefined
let alive = true

async function load() {
  clearTimeout(poll)
  try {
    status.value = await api.memoryModels()
  } catch { /* the last known state stays */ }
  // Retried even if the first response never arrived
  if (alive && (!status.value || status.value.installing)) poll = setTimeout(load, status.value ? 1500 : 5000)
}
async function install() {
  busy.value = true
  try {
    status.value = await api.installMemoryModels()
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
    load()
  }
}
onMounted(load)
onBeforeUnmount(() => { alive = false; clearTimeout(poll) })
</script>

<template>
  <section v-if="status" class="rounded-xl border bg-card p-3 shadow-xs sm:p-4">
    <div class="flex items-start gap-3">
      <div class="min-w-0 flex-1">
        <h2 class="flex items-center gap-1.5 text-[13px] font-medium"><Brain class="size-3.5" /> {{ t('memoryModels.title') }}</h2>
        <p class="mt-0.5 text-xs text-muted-foreground">{{ t('memoryModels.hint') }}</p>
      </div>
      <span v-if="status.installed && !status.error && !status.installing" class="flex shrink-0 items-center gap-1 rounded bg-success/15 px-1.5 py-0.5 text-[11px] font-medium text-success">
        <CircleCheck class="size-3" /> {{ t('memoryModels.installed') }}
      </span>
      <span v-else-if="status.installing" class="flex shrink-0 items-center gap-1 text-[11px] text-muted-foreground tabular-nums">
        <LoaderCircle class="size-3 animate-spin" /> {{ status.percent >= 100 ? t('memoryModels.checking') : t('memoryModels.installing', { n: status.percent }) }}
      </span>
      <Button v-else-if="status.supported" variant="outline" size="sm" class="h-7 shrink-0 px-2 text-xs" :disabled="busy" @click="install">
        <LoaderCircle v-if="busy" class="size-3.5 animate-spin" /> {{ status.installed ? t('memoryModels.repair') : status.error ? t('memoryModels.retry') : t('memoryModels.install') }}
      </Button>
    </div>
    <div
      v-if="status.installing" class="mt-2.5 h-1 overflow-hidden rounded-full bg-muted" role="progressbar"
      :aria-valuenow="status.percent" aria-valuemin="0" aria-valuemax="100" :aria-label="t('memoryModels.title')"
    >
      <div class="h-full bg-primary transition-[width]" :style="{ width: `${status.percent}%` }" />
    </div>
    <p v-if="!status.supported" class="mt-2 text-[11px] text-muted-foreground">{{ t('memoryModels.unsupported') }}</p>
    <p v-else-if="status.error && !status.installing" class="mt-2 text-[11px] break-all text-destructive">{{ t(status.installed ? 'memoryModels.broken' : 'memoryModels.failed') }}: {{ status.error }}</p>
    <p v-else-if="!status.installed" class="mt-2 text-[11px] text-muted-foreground">{{ t('memoryModels.size', { n: status.sizeMb }) }}</p>
  </section>
</template>
