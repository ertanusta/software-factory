import { reactive } from 'vue'
import { api, type Job, type SlotView, type TranscriptItem } from '@/api'
import { forgetJob } from '@/stores/notify'

/** Per-project job/slot state; kept current over SSE. Reset on switching projects. */
export const jobsState = reactive({
  projectId: null as string | null,
  jobs: [] as Job[],
  slots: [] as SlotView[],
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

export function removeJob(jobId: string) {
  jobsState.jobs = jobsState.jobs.filter(j => j.id !== jobId)
  delete jobsState.transcripts[jobId]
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
