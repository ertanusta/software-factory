// Jobs screen: Backlog rules of the server, search and label filter, and the form of a job.
import type { Job, JobKind, Priority, Stage } from '@/api/types'

/** First stage that runs, following the choices on the card (server `Job::first_stage`) */
export const firstStage = (j: Pick<Job, 'runAnalysis' | 'runPlanning'>): Stage =>
  j.runAnalysis !== false ? 'analysis' : j.runPlanning !== false ? 'planning' : 'development'

/** Nothing has run for the job, so it can go back to the Backlog (server `Job::untouched`) */
export const canBacklog = (j: Job): boolean =>
  j.stage !== 'backlog' && j.state !== 'running' && j.state !== 'question'
  && !j.sessions.length && !j.checks?.length && !j.questions.length && !j.prs?.length
  && !j.slot && !j.branch && !j.splitFrom && !j.splitInto?.length

/** A card no agent works on: in the Backlog, or closed by hand */
export const isCard = (j: Job): boolean => j.stage === 'backlog' || !!j.byHand

const waits = (j: Job) => j.state === 'waiting' && !j.sessions.some(s => s.stage === j.stage)
/** Can the choice still change (server `Action::Choose`) */
export const canChooseAnalysis = (j: Job) => j.stage === 'backlog' || (j.stage === 'analysis' && waits(j))
export const canChoosePlanning = (j: Job) =>
  (j.stage === 'backlog' || j.stage === 'analysis' || (j.stage === 'planning' && waits(j))) && !j.tasks.length

/** Same result for upper and lower case in both languages (I/ı/İ/i) */
export const fold = (s: string) => s.toLocaleLowerCase('tr').replace(/ı/g, 'i')

export function allLabels(jobs: Job[]): string[] {
  const out = new Map<string, string>()
  for (const j of jobs) for (const l of j.labels ?? []) if (!out.has(fold(l))) out.set(fold(l), l)
  return [...out.values()].sort((a, b) => a.localeCompare(b))
}

export function matches(j: Job, query: string, label: string): boolean {
  if (label && !j.labels?.some(l => fold(l) === fold(label))) return false
  const text = fold([j.key, j.title, j.requirement.text, ...(j.labels ?? [])].join('\n'))
  return fold(query).split(/\s+/).every(w => text.includes(w))
}

export interface JobDraft {
  kind: JobKind
  priority: Priority
  title: string
  text: string
  criteria: string[]
  repos: string[]
  labels: string[]
  runAnalysis: boolean
  runPlanning: boolean
}

export const draftOf = (j: Job): JobDraft => ({
  kind: j.kind, priority: j.priority, title: j.title,
  text: j.requirement.text, criteria: j.requirement.criteria.length ? [...j.requirement.criteria] : [''], repos: [...j.requirement.repos],
  labels: [...(j.labels ?? [])],
  runAnalysis: j.runAnalysis !== false, runPlanning: j.runPlanning !== false,
})

export const requirementOf = (d: JobDraft) => ({ text: d.text.trim(), criteria: d.criteria.map(c => c.trim()).filter(Boolean), repos: [...d.repos] })

// ---------- view, remembered per browser ----------
export type JobsView = 'list' | 'board'
const VIEW_KEY = 'sf-jobs-view'
export function savedView(): JobsView {
  try { return localStorage.getItem(VIEW_KEY) === 'board' ? 'board' : 'list' } catch { return 'list' }
}
export function saveView(v: JobsView) {
  try { localStorage.setItem(VIEW_KEY, v) } catch { /* lasts until the page closes */ }
}
