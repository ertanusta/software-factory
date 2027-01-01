<script setup lang="ts">
// Version of Software Factory and the update button
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { toast } from 'vue-sonner'
import { CircleCheck, CircleFadingArrowUp, ExternalLink, LoaderCircle } from 'lucide-vue-next'
import { api, type UpdateStatus } from '@/api'
import { t } from '@/i18n'
import { Button } from '@/components/ui/button'

/** How long the server may stay unreachable while it restarts */
const RESTART_MS = 60_000

const status = ref<UpdateStatus | null>(null)
const checking = ref(false)
const checkError = ref('')
const starting = ref(false)
/** The server did not come back after the update */
const lost = ref(false)
let poll: ReturnType<typeof setTimeout> | undefined
let alive = true
let seenAt = 0

const running = computed(() => !!status.value && status.value.phase !== 'idle')
const progress = computed(() => {
  if (status.value?.phase === 'downloading') return t('update.downloading', { n: status.value.percent })
  return t(status.value?.phase === 'installing' ? 'update.installing' : 'update.restarting')
})

async function check() {
  checking.value = true
  checkError.value = ''
  try {
    status.value = await api.checkUpdate()
  } catch (e) {
    checkError.value = (e as Error).message
  } finally {
    checking.value = false
  }
}
/** Follows a running update; the page is reloaded when the new version answers */
async function follow() {
  clearTimeout(poll)
  const before = status.value?.current
  try {
    const now = await api.updateStatus()
    seenAt = Date.now()
    if (before && now.current !== before) return location.reload()
    status.value = now
  } catch {
    if (Date.now() - seenAt > RESTART_MS) {
      lost.value = true
      return
    }
    if (status.value) status.value.phase = 'restarting'
  }
  if (alive && running.value) poll = setTimeout(follow, 700)
}
async function install() {
  starting.value = true
  try {
    status.value = await api.installUpdate()
    seenAt = Date.now()
    follow()
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    starting.value = false
  }
}
onMounted(async () => {
  try {
    status.value = await api.updateStatus()
  } catch { /* the check below reports it */ }
  if (running.value) {
    seenAt = Date.now()
    follow()
  } else {
    check()
  }
})
onBeforeUnmount(() => { alive = false; clearTimeout(poll) })
</script>

<template>
  <section v-if="status" class="rounded-xl border bg-card p-3 shadow-xs sm:p-4">
    <div class="flex items-start gap-3">
      <div class="min-w-0 flex-1">
        <h2 class="flex items-center gap-1.5 text-[13px] font-medium"><CircleFadingArrowUp class="size-3.5" /> {{ t('update.title') }}</h2>
        <p class="mt-0.5 flex flex-wrap items-center gap-x-2 text-xs text-muted-foreground">
          <span>{{ t('update.current', { v: status.current }) }}</span>
          <a v-if="status.available && status.page" :href="status.page" target="_blank" rel="noopener" class="inline-flex items-center gap-1 text-primary hover:underline">
            {{ t('update.notes', { v: status.latest ?? '' }) }} <ExternalLink class="size-3" />
          </a>
        </p>
      </div>
      <span v-if="running && !lost" class="flex shrink-0 items-center gap-1 text-[11px] text-muted-foreground tabular-nums" role="status">
        <LoaderCircle class="size-3 animate-spin" /> {{ progress }}
      </span>
      <template v-else-if="!lost">
        <span v-if="status.latest && !status.available && !checking && !checkError" class="flex h-7 shrink-0 items-center gap-1 rounded bg-success/15 px-1.5 text-[11px] font-medium text-success">
          <CircleCheck class="size-3" /> {{ t('update.upToDate') }}
        </span>
        <Button v-if="status.available && status.packaged" size="sm" class="h-7 shrink-0 px-2 text-xs" :disabled="starting" @click="install">
          <LoaderCircle v-if="starting" class="size-3.5 animate-spin" /> {{ t('update.install', { v: status.latest ?? '' }) }}
        </Button>
        <Button v-else variant="outline" size="sm" class="h-7 shrink-0 px-2 text-xs" :disabled="checking" @click="check">
          <LoaderCircle v-if="checking" class="size-3.5 animate-spin" /> {{ t('update.check') }}
        </Button>
      </template>
    </div>
    <div
      v-if="status.phase === 'downloading'" class="mt-2.5 h-1 overflow-hidden rounded-full bg-muted" role="progressbar"
      :aria-valuenow="status.percent" aria-valuemin="0" aria-valuemax="100" :aria-label="t('update.title')"
    >
      <div class="h-full bg-primary transition-[width]" :style="{ width: `${status.percent}%` }" />
    </div>
    <p v-if="lost" class="mt-2 text-[11px] text-destructive">{{ t('update.lost') }}</p>
    <p v-else-if="running" class="mt-2 text-[11px] text-muted-foreground">{{ t('update.wait') }}</p>
    <p v-else-if="status.error || checkError" class="mt-2 text-[11px] break-words text-destructive">{{ status.error ? `${t('update.failed')}: ${status.error}` : checkError }}</p>
    <p v-else-if="!status.packaged" class="mt-2 text-[11px] text-muted-foreground">{{ t('update.source') }}</p>
    <p v-else-if="status.available" class="mt-2 text-[11px] text-muted-foreground">{{ t('update.restartNote') }}</p>
    <p v-else-if="!status.latest && !checking" class="mt-2 text-[11px] text-muted-foreground">{{ t('update.none') }}</p>
  </section>
</template>
