<script setup lang="ts">
// The job's changes; notes left on lines go to the agent together
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { LoaderCircle, RefreshCw, SendHorizontal, Trash2 } from 'lucide-vue-next'
import { api, type Job, type JobDiff, type ReviewNote } from '@/api'
import { t } from '@/i18n'
import { canSendNotes, loadDrafts, saveDrafts, type DraftNote } from '@/lib/diff'
import { upsertJob } from '@/stores/jobs'
import { Button } from '@/components/ui/button'
import DiffFileView from './DiffFileView.vue'

const props = defineProps<{ job: Job }>()
const emit = defineEmits<{ sent: [live: boolean] }>()

const diff = ref<JobDiff | null>(null)
const error = ref('')
const loading = ref(false)
const sending = ref(false)
const notes = ref<DraftNote[]>(loadDrafts(props.job.id))
watch(notes, v => saveDrafts(props.job.id, v), { deep: true })

let seq = 0
async function load() {
  const id = ++seq
  loading.value = true
  error.value = ''
  try {
    const d = await api.jobDiff(props.job.projectId, props.job.id)
    if (id === seq) diff.value = d
  } catch (e) {
    if (id === seq) error.value = (e as Error).message
  } finally {
    if (id === seq) loading.value = false
  }
}
// While an agent works the user refreshes; when it stops or a task is committed the diff is read again
watch(() => [props.job.state, props.job.stage, props.job.tasks.filter(x => x.state === 'done').length], load, { immediate: true })

const repos = computed(() => diff.value?.repos ?? [])
const many = computed(() => repos.value.length > 1)
const files = computed(() => repos.value.flatMap(r => r.files))
const total = computed(() => files.value.reduce((s, f) => ({ added: s.added + f.added, removed: s.removed + f.removed }), { added: 0, removed: 0 }))
const notesOf = (repo: string, path: string) => notes.value.filter(n => n.repo === repo && n.path === path)
/** Notes on files that are no longer in the diff */
const orphans = computed(() => (diff.value ? notes.value.filter(n => !repos.value.some(r => r.repo === n.repo && r.files.some(f => f.path === n.path))) : []))
const allowed = computed(() => canSendNotes(props.job))

function add(n: ReviewNote) {
  notes.value.push({ ...n, id: `${Date.now()}-${Math.random().toString(36).slice(2, 8)}` })
}
function change(id: string, text: string) {
  const n = notes.value.find(x => x.id === id)
  if (n) n.text = text
}
function remove(id: string) {
  notes.value = notes.value.filter(n => n.id !== id)
}

async function send() {
  const live = props.job.state === 'running'
  const batch = [...notes.value]
  sending.value = true
  try {
    upsertJob(await api.sendDiffNotes(props.job.projectId, props.job.id, batch.map(({ id: _, ...n }) => n)))
    // Written while the request ran: stays as a draft
    const sent = new Set(batch.map(n => n.id))
    notes.value = notes.value.filter(n => !sent.has(n.id))
    toast.success(t(live ? 'jobs.diff.sentLive' : 'jobs.diff.sentBack'))
    emit('sent', live)
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    sending.value = false
  }
}
</script>

<template>
  <div class="flex h-full flex-col">
    <div class="flex items-center gap-2 border-b px-3 py-1.5 text-[11px] text-muted-foreground sm:px-4">
      <span v-if="diff" class="min-w-0 flex-1 truncate">
        {{ t('jobs.diff.files', { n: files.length }, files.length) }} · <span class="text-success tabular-nums">+{{ total.added }}</span> <span class="text-destructive tabular-nums">−{{ total.removed }}</span>
        · {{ t(diff.live ? 'jobs.diff.fromSlot' : 'jobs.diff.fromBranch') }}
      </span>
      <span v-else class="flex-1" />
      <button type="button" class="flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-accent hover:text-foreground" :disabled="loading" @click="load">
        <RefreshCw class="size-3" :class="loading && 'animate-spin'" /> {{ t('jobs.diff.refresh') }}
      </button>
    </div>

    <div class="min-h-0 flex-1 space-y-2 overflow-y-auto px-3 py-3 sm:px-4">
      <p v-if="error" class="text-xs text-destructive">{{ error }}</p>
      <p v-else-if="!diff" class="flex items-center gap-1.5 text-xs text-muted-foreground"><LoaderCircle class="size-3.5 animate-spin" /> {{ t('jobs.diff.loading') }}</p>
      <template v-else>
        <div v-for="n in orphans" :key="n.id" class="flex items-start gap-2 rounded-lg border border-warning/40 px-2 py-1.5 text-xs">
          <p class="min-w-0 flex-1 break-words whitespace-pre-wrap"><span class="font-mono text-[11px] text-muted-foreground">{{ n.path }}:{{ n.start }}</span> {{ n.text }}</p>
          <button type="button" class="text-muted-foreground hover:text-destructive" :aria-label="t('common.delete')" @click="remove(n.id)"><Trash2 class="size-3.5" /></button>
        </div>
        <p v-if="!files.length && !repos.some(r => r.error)" class="py-8 text-center text-[13px] text-muted-foreground">{{ t('jobs.diff.empty') }}</p>
        <template v-for="r in repos" :key="r.repo">
          <p v-if="many && (r.files.length || r.error)" class="pt-1 font-mono text-[11px] text-muted-foreground">{{ r.repo }}</p>
          <p v-if="r.error" class="text-xs text-destructive">{{ t('jobs.diff.repoError', { error: r.error }) }}</p>
          <DiffFileView
            v-for="f in r.files" :key="`${r.repo}:${f.path}`" :repo="r.repo" :file="f" :notes="notesOf(r.repo, f.path)"
            @add="add" @change="change" @remove="remove"
          />
        </template>
      </template>
    </div>

    <div v-if="notes.length" class="flex items-center gap-2 border-t px-3 py-2 sm:px-4">
      <p class="min-w-0 flex-1 text-[11px] text-muted-foreground">
        {{ allowed ? t(job.state === 'running' ? 'jobs.diff.sendLiveHint' : 'jobs.diff.sendBackHint') : t('jobs.diff.sendBlocked') }}
      </p>
      <Button size="sm" class="h-7 px-2 text-xs" :disabled="!allowed || sending" @click="send">
        <LoaderCircle v-if="sending" class="size-3.5 animate-spin" /><SendHorizontal v-else class="size-3.5" />
        {{ t('jobs.diff.send', { n: notes.length }, notes.length) }}
      </Button>
    </div>
  </div>
</template>
