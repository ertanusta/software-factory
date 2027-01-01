// Browser notifications and the count in the tab title for jobs that wait for the user, across all projects.
import { computed, reactive, ref } from 'vue'
import { api, type Job } from '@/api'
import { t } from '@/i18n'
import { attentionOf, type Attention } from '@/lib/attention'
import { defaultTab } from '@/lib/questions'
import { appState } from '@/stores/app'

const STORAGE_KEY = 'sf.notifications'

interface Seen { projectId: string; updatedAt: string; attention: Attention | null }
const seen = reactive(new Map<string, Seen>())
/** False until the first full read: what is already waiting when the page opens is not announced */
let ready = false
/** Set in main.ts; importing the router here would be a cycle */
let openJob: (path: string) => void = () => {}
export const onOpenJob = (f: typeof openJob) => { openJob = f }

export const notificationsSupported = typeof window !== 'undefined' && 'Notification' in window
export const permission = ref<NotificationPermission>(notificationsSupported ? Notification.permission : 'denied')
const wanted = ref(readWanted())
export const notificationsOn = computed(() => wanted.value && permission.value === 'granted')

/** Jobs that stopped and need the user; finished ones are announced but not counted */
export const waitingCount = computed(() => {
  const projects = new Set(appState.projects.map(p => p.id))
  return [...seen.values()].filter(s => s.attention && s.attention.kind !== 'done' && projects.has(s.projectId)).length
})

function readWanted(): boolean {
  try { return localStorage.getItem(STORAGE_KEY) === 'on' } catch { return false }
}

/** Must run from a click: the browser asks for permission only then */
export async function setNotifications(on: boolean) {
  if (on && notificationsSupported && Notification.permission !== 'granted') permission.value = await Notification.requestPermission()
  wanted.value = on && permission.value === 'granted'
  try { localStorage.setItem(STORAGE_KEY, wanted.value ? 'on' : 'off') } catch { /* lasts until the page closes */ }
}

export function trackJob(job: Job) {
  const before = seen.get(job.id)
  if (before && Date.parse(before.updatedAt) > Date.parse(job.updatedAt)) return
  const attention = attentionOf(job)
  seen.set(job.id, { projectId: job.projectId, updatedAt: job.updatedAt, attention })
  if (ready && attention && attention.signature !== before?.attention?.signature) announce(job, attention)
}

export function forgetJob(jobId: string) {
  seen.delete(jobId)
}

/** Reads the jobs of every project: at start, and after a lost connection to catch what was missed */
export async function syncAttention() {
  await Promise.all(appState.projects.map(async (p) => {
    try {
      const jobs = await api.listJobs(p.id)
      const ids = new Set(jobs.map(j => j.id))
      for (const [id, s] of seen) if (s.projectId === p.id && !ids.has(id)) seen.delete(id)
      jobs.forEach(trackJob)
    } catch { /* kept as is; updated by the next event */ }
  }))
  ready = true
}

function announce(job: Job, attention: Attention) {
  if (!notificationsOn.value || (document.visibilityState === 'visible' && document.hasFocus())) return
  const project = appState.projects.find(p => p.id === job.projectId)?.name
  try {
    // The tag makes several open tabs show a single notification
    const n = new Notification(`${job.key} · ${t(`notify.kinds.${attention.kind}`)}`, {
      body: [job.title, project].filter(Boolean).join('\n'),
      tag: `${job.id}:${attention.signature}`,
      icon: '/favicon.svg',
    })
    n.onclick = () => {
      window.focus()
      n.close()
      openJob(`/projects/${job.projectId}/jobs?job=${job.id}&tab=${defaultTab(job)}`)
    }
  } catch { /* some mobile browsers only allow notifications from a service worker */ }
}
