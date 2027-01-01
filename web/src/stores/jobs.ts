import { reactive } from 'vue'
import { api, type Job, type SlotView, type TranscriptItem, type Unmerged } from '@/api'
import { toast } from 'vue-sonner'
import { t } from '@/i18n'
import { dropDraft } from '@/stores/drafts'
import { forgetJob } from '@/stores/notify'

/** Per-project job/slot state; kept current over SSE. Reset on switching projects. */
export const jobsState = reactive({
  projectId: null as string | null,
  jobs: [] as Job[],
  slots: [] as SlotView[],
  /** Finished jobs not found in the project folder's branch, by job id */
  unmerged: {} as Record<string, Unmerged>,
  transcripts: {} as Record<string, TranscriptItem[]>,
  loading: false,
})

/** Maximum items kept in a transcript (server limit) */
const MAX_ITEMS = 500
let slotTimer: ReturnType<typeof setTimeout> | null = null

export async function refreshSlots() {
  const pid = jobsState.projectId
  if (!pid) return
  try {
    const slots = await api.listSlots(pid)
    if (jobsState.projectId === pid) jobsState.slots = slots
  } catch { /* refreshed on the next event */ }
}

let unmergedAt = 0

/** Asked when the jobs page opens, when a job finishes, and when the user comes back to the window (they may have
 * merged meanwhile, so at most every 30 s then) */
export async function refreshUnmerged(force = true) {
  const pid = jobsState.projectId
  if (!pid || (!force && Date.now() - unmergedAt < 30_000)) return
  unmergedAt = Date.now()
  try {
    const list = await api.unmerged(pid)
    if (jobsState.projectId === pid) jobsState.unmerged = Object.fromEntries(list.map(u => [u.jobId, u]))
  } catch { /* the labels stay as they were */ }
}

function scheduleSlots() {
  if (slotTimer) clearTimeout(slotTimer)
  slotTimer = setTimeout(() => { slotTimer = null; refreshSlots() }, 300)
}

/** Loads jobs and slots; on switching to another project the state is reset first. */
export async function openProject(projectId: string) {
  if (jobsState.projectId !== projectId) {
    jobsState.projectId = projectId
    jobsState.jobs = []
    jobsState.slots = []
    jobsState.unmerged = {}
    jobsState.transcripts = {}
  }
  jobsState.loading = true
  try {
    const [jobs, slots] = await Promise.all([api.listJobs(projectId), api.listSlots(projectId)])
    if (jobsState.projectId !== projectId) return
    jobsState.jobs = jobs
    jobsState.slots = slots
  } finally {
    if (jobsState.projectId === projectId) jobsState.loading = false
  }
}

export function upsertJob(j: Job) {
  if (j.projectId !== jobsState.projectId) return
  const i = jobsState.jobs.findIndex(x => x.id === j.id)
  if (i === -1) jobsState.jobs.push(j)
  // The answer to a request can arrive after a newer version from the event stream
  else if (Date.parse(j.updatedAt) < Date.parse(jobsState.jobs[i]!.updatedAt)) return
  else jobsState.jobs[i] = j
  scheduleSlots()
}

/** A start that fails does so right after the answer: wait a moment before telling that it worked */
export async function announceStart(jobId: string, okMsg: string) {
  await new Promise(r => setTimeout(r, 400))
  const j = jobsState.jobs.find(x => x.id === jobId)
  if (j && (j.state === 'failed' || j.state === 'blocked')) toast.error(j.note.trim() || t(`jobs.states.${j.state}`))
  else toast.success(okMsg)
}

export function removeJob(jobId: string) {
  jobsState.jobs = jobsState.jobs.filter(j => j.id !== jobId)
  delete jobsState.transcripts[jobId]
  delete jobsState.unmerged[jobId]
  dropDraft(jobId)
  forgetJob(jobId)
  scheduleSlots()
}

export async function loadTranscript(jobId: string, limit = 200) {
  const pid = jobsState.projectId
  if (!pid) return
  const items = await api.transcript(pid, jobId, limit)
  if (jobsState.projectId === pid) jobsState.transcripts[jobId] = items
}

export function pushTranscript(jobId: string, item: TranscriptItem) {
  // The transcript of a job not yet loaded is fetched in full when opened
  const list = jobsState.transcripts[jobId]
  if (!list) return
  // Subagent running → done: the same item's status is updated
  if (item.kind === 'subagent' && item.status === 'done') {
    for (let i = list.length - 1; i >= 0; i--) {
      const x = list[i]!
      if (x.kind === 'subagent' && x.name === item.name && x.task === item.task && x.status === 'running') {
        list[i] = item
        return
      }
    }
  }
  list.push(item)
  if (list.length > MAX_ITEMS) list.splice(0, list.length - MAX_ITEMS)
}
