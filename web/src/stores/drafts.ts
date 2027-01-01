// Unsaved text of the cards, by job. Lives outside the components, so that it survives closing the panel, full
// screen and a resize, and is saved before a job is started or moved from anywhere. Only in memory: it also
// holds the user's private notes.
import { reactive } from 'vue'
import { api, type Job } from '@/api'
import { t } from '@/i18n'
import { canChooseAnalysis, canChoosePlanning, draftOf, type JobDraft } from '@/lib/board'
import { changedFields, patchOf, rebase, saved, startEdit, type Edit, type Field } from '@/lib/draft'
import { jobsState, upsertJob } from '@/stores/jobs'

export interface CardDraft extends Edit {
  /** Notes on the server; `null` until they have loaded */
  stored: string | null
  notes: string
  /** Notes saved elsewhere while these were edited */
  otherNotes: string | null
}

const drafts = reactive<Record<string, CardDraft>>({})

/** The draft of a job, with the latest server values in the fields that were not touched */
export function draftFor(job: Job): CardDraft {
  const server = draftOf(job)
  drafts[job.id] ??= { ...startEdit(server), stored: null, notes: '', otherNotes: null }
  rebase(drafts[job.id]!, server)
  return drafts[job.id]!
}

/** Fields that cannot be saved (any more) */
export function lockedFields(job: Job): Field[] {
  return [
    ...(job.stage === 'backlog' ? [] : ['text', 'criteria', 'repos'] as const),
    ...(!job.byHand && canChooseAnalysis(job) ? [] : ['runAnalysis'] as const),
    ...(!job.byHand && canChoosePlanning(job) ? [] : ['runPlanning'] as const),
  ]
}

export const notesChanged = (d: CardDraft) => d.stored !== null && d.notes !== d.stored
/** Text as it would be after a save */
export const draftText = (job: Job) => (drafts[job.id]?.draft.text ?? job.requirement.text).trim()
export function hasDraft(jobId: string): boolean {
  const d = drafts[jobId]
  return !!d && (notesChanged(d) || changedFields(d).length > 0)
}
export const dropDraft = (jobId: string) => { delete drafts[jobId] }

export async function loadNotes(job: Job) {
  const d = draftFor(job)
  if (notesChanged(d)) return
  const { text } = await api.userNotes(job.projectId, job.id)
  // Typed while the answer was on its way: keep that
  if (notesChanged(d)) return
  d.stored = text
  d.notes = text
}

/** The same field was changed here and elsewhere; the card shows both */
export class DraftConflict extends Error {}

/** Saves what was typed on the card of the job, if anything was. Throws if it could not. */
export async function saveDraft(old: Job): Promise<Job> {
  const job = jobsState.jobs.find(j => j.id === old.id) ?? old
  const d = drafts[job.id]
  if (!d) return job
  const locked = lockedFields(job)
  if (rebase(d, draftOf(job)).some(f => !locked.includes(f))) throw new DraftConflict(t('jobs.card.conflictFirst', { key: job.key }))
  if (notesChanged(d)) {
    const { text } = await api.userNotes(job.projectId, job.id)
    const mine = d.notes
    if (text !== d.stored && text !== mine) {
      d.otherNotes = text
      throw new DraftConflict(t('jobs.card.conflictFirst', { key: job.key }))
    }
    if (text !== mine) await api.saveUserNotes(job.projectId, job.id, mine)
    d.stored = mine
  }
  const body = patchOf(d, locked)
  if (!body) return job
  const sent = JSON.parse(JSON.stringify(d.draft)) as JobDraft
  const after = await api.updateJob(job.projectId, job.id, body)
  saved(d, sent, draftOf(after), locked)
  upsertJob(after)
  return after
}

/** Every start and move goes through here: without the typed text saved, the step is not taken */
export async function saveFirst(job: Job, step: () => Promise<Job>): Promise<Job> {
  await saveDraft(job)
  return step()
}

// ---------- new job dialog ----------
/** Kept when the dialog closes without creating the job */
export const newJob = reactive({ projectId: '', draft: null as JobDraft | null })
const typed = (d: JobDraft | null) => !!d && (!!d.title.trim() || !!d.text.trim() || d.criteria.some(c => !!c.trim()) || d.labels.length > 0)
export const newJobTyped = () => typed(newJob.draft)

window.addEventListener('beforeunload', (e) => {
  if (newJobTyped() || Object.keys(drafts).some(hasDraft)) e.preventDefault()
})
