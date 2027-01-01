<script setup lang="ts">
// Job detail > Memory: this job's notes (add/edit/delete, distill again) and the older notes the job used
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { Plus, RefreshCw } from 'lucide-vue-next'
import { api, type Job, type JobMemory, type MemoryNote } from '@/api'
import { t } from '@/i18n'
import { queueStateKey, waitReasonKey } from '@/lib/memory'
import { relativeTime } from '@/lib/format'
import { Button } from '@/components/ui/button'
import NoteRow from '@/components/memory/NoteRow.vue'
import NoteEditDialog from '@/components/memory/NoteEditDialog.vue'
import ConfirmDialog from '@/components/memory/ConfirmDialog.vue'
import QueueError from '@/components/memory/QueueError.vue'

const props = defineProps<{ job: Job; data: JobMemory | null }>()
const emit = defineEmits<{ reload: [] }>()

// While distillation is pending/running the queue row refreshes itself
let timer: ReturnType<typeof setInterval> | null = null
watch(() => props.data?.queue?.state, (s) => {
  if (timer) { clearInterval(timer); timer = null }
  if (s === 'queued' || s === 'running') timer = setInterval(() => emit('reload'), 10000)
}, { immediate: true })
onBeforeUnmount(() => { if (timer) clearInterval(timer) })

// Superseded notes are in a separate, collapsed, read-only section (restore is in the Health tab)
const current = computed(() => props.data?.notes.filter((n) => n.status !== 'superseded') ?? [])
const replaced = computed(() => props.data?.notes.filter((n) => n.status === 'superseded') ?? [])

const editing = ref<MemoryNote | null>(null)
const editOpen = ref(false)
function openNew() { editing.value = null; editOpen.value = true }
function openEdit(n: MemoryNote) { editing.value = n; editOpen.value = true }

const busy = ref(false)
const deleting = ref<MemoryNote | null>(null)
const deleteOpen = ref(false)
function askDelete(n: MemoryNote) { deleting.value = n; deleteOpen.value = true }
async function doDelete() {
  if (!deleting.value) return
  busy.value = true
  try {
    await api.deleteNote(props.job.projectId, deleting.value.id)
    toast.success(t('memory.note.deleted'))
    deleteOpen.value = false
    emit('reload')
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}

const redistillOpen = ref(false)
async function redistill() {
  busy.value = true
  try {
    await api.redistill(props.job.projectId, props.job.id)
    toast.success(t('memory.job.redistilled'))
    redistillOpen.value = false
    emit('reload')
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}

const verdictTone = { useful: 'border-green-500/40 bg-green-500/10 text-green-700 dark:text-green-400', irrelevant: 'bg-muted/50 text-muted-foreground' } as const
</script>

<template>
  <div class="h-full space-y-4 overflow-y-auto px-3 py-3 sm:px-4">
    <section class="space-y-1.5">
      <div class="flex flex-wrap items-center gap-2">
        <h3 class="text-xs font-semibold">{{ t('memory.job.notes') }}</h3>
        <span class="ml-auto flex gap-1.5">
          <Button v-if="job.stage === 'done'" variant="outline" size="sm" class="h-7 px-2 text-xs" :disabled="busy || data?.queue?.state === 'running'" @click="redistillOpen = true">
            <RefreshCw class="size-3" /> {{ t('memory.job.redistill') }}
          </Button>
          <Button size="sm" class="h-7 px-2 text-xs" @click="openNew"><Plus class="size-3.5" /> {{ t('memory.note.add') }}</Button>
        </span>
      </div>
      <div v-if="data?.queue" class="rounded-md border px-2.5 py-1.5 text-[11px]">
        <p class="flex flex-wrap gap-x-2">
          <span class="font-medium">{{ t('memory.job.queue', { state: t(queueStateKey(data.queue.state)) }) }}</span>
          <span class="text-muted-foreground">{{ relativeTime(data.queue.finishedAt ?? data.queue.startedAt ?? data.queue.queuedAt) }}</span>
          <span v-if="data.queue.attempts" class="text-muted-foreground">{{ t('memory.queue.attempts', { n: data.queue.attempts }) }}</span>
        </p>
        <p v-if="data.queue.state === 'queued' && data.queue.waitReason" class="text-amber-700 dark:text-amber-400">{{ t(waitReasonKey(data.queue.waitReason)) }}</p>
        <QueueError v-if="data.queue.state === 'failed' || data.queue.state === 'skipped'" :item="data.queue" />
      </div>
      <p v-if="!data?.notes.length" class="text-xs text-muted-foreground">{{ t('memory.job.notesEmpty') }}</p>
      <div v-if="current.length" class="divide-y rounded-lg border">
        <NoteRow v-for="n in current" :key="n.id" :note="n" :project-id="job.projectId" hide-job editable @edit="openEdit" @delete="askDelete" />
      </div>
      <details v-if="replaced.length" class="group">
        <summary class="cursor-pointer text-xs text-muted-foreground select-none">{{ t('memory.job.replaced', { n: replaced.length }) }}</summary>
        <p class="mt-1 text-[11px] text-muted-foreground">{{ t('memory.job.replacedHint') }}</p>
        <div class="mt-1 divide-y rounded-lg border opacity-75">
          <NoteRow v-for="n in replaced" :key="n.id" :note="n" :project-id="job.projectId" hide-job />
        </div>
      </details>
    </section>

    <section class="space-y-1.5">
      <h3 class="text-xs font-semibold">{{ t('memory.job.used') }}</h3>
      <p v-if="!data?.used.length" class="text-xs text-muted-foreground">{{ t('memory.job.usedEmpty') }}</p>
      <div v-else class="divide-y rounded-lg border">
        <div v-for="(u, i) in data.used" :key="i">
          <NoteRow :note="u.note" :project-id="job.projectId" :from-archive="u.fromArchive" />
          <p class="flex flex-wrap items-center gap-x-2 gap-y-0.5 px-3 pb-2 text-[11px] text-muted-foreground">
            <span>{{ t(`jobs.stages.${u.stage}`) }}</span>
            <span>{{ relativeTime(u.at) }}</span>
            <span class="rounded border px-1.5 py-px text-[10px]" :class="u.verdict ? verdictTone[u.verdict] : ''">{{ t(`memory.job.verdicts.${u.verdict ?? 'none'}`) }}</span>
            <span class="w-full break-words italic" lang="en">“{{ u.query }}”</span>
          </p>
        </div>
      </div>
    </section>
  </div>
  <NoteEditDialog v-model:open="editOpen" :project-id="job.projectId" :note="editing" :job-id="job.id" @saved="emit('reload')" />
  <ConfirmDialog
    v-model:open="deleteOpen" destructive :busy="busy" :action="t('memory.note.delete')"
    :title="t('memory.note.deleteTitle', { label: deleting?.label ?? '' })" :description="t('memory.note.deleteDesc')" @confirm="doDelete"
  />
  <ConfirmDialog
    v-model:open="redistillOpen" :busy="busy" :action="t('memory.job.redistill')"
    :title="t('memory.job.redistillTitle')" :description="t('memory.job.redistillDesc')" @confirm="redistill"
  />
</template>
