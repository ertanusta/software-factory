// Notes on the job's diff. Drafts live in this browser until they are sent; each keeps the lines it was written
// on, so it is found again after the agent changes the file.
import type { DiffFile, DiffLine, Job, ReviewNote } from '@/api/types'

export interface DraftNote extends ReviewNote { id: string }

const KEY = 'sf.diffNotes.'
const SIGN = { context: ' ', add: '+', del: '-' } as const
const MAX_EXCERPT = 3800

export function loadDrafts(jobId: string): DraftNote[] {
  try {
    const v = JSON.parse(localStorage.getItem(KEY + jobId) ?? '[]')
    return Array.isArray(v) ? v : []
  } catch { return [] }
}

export function saveDrafts(jobId: string, notes: DraftNote[]) {
  try {
    if (notes.length) localStorage.setItem(KEY + jobId, JSON.stringify(notes))
    else localStorage.removeItem(KEY + jobId)
  } catch { /* storage off: the notes last until the page closes */ }
}

const signed = (l: DiffLine) => SIGN[l.kind] + l.text

/** Place and excerpt of a note on neighbouring lines of one hunk */
export function anchor(lines: DiffLine[]): Pick<ReviewNote, 'old' | 'start' | 'end' | 'excerpt'> {
  // Only removed lines: their numbers exist in the old version alone
  const old = lines.every(l => l.kind === 'del')
  const nums = lines.map(l => (old ? l.old : l.new)).filter((n): n is number => n !== undefined)
  return { old, start: Math.min(...nums), end: Math.max(...nums), excerpt: lines.map(signed).join('\n').slice(0, MAX_EXCERPT) }
}

/** Where to show a note now: `[hunk, line]` of its last line, or null if that line is no longer in the diff */
export function locate(note: ReviewNote, file: DiffFile): [number, number] | null {
  const last = note.excerpt.split('\n').at(-1) ?? ''
  let best: [number, number] | null = null
  let distance = Infinity
  file.hunks.forEach((h, hi) => h.lines.forEach((l, li) => {
    if (signed(l) !== last) return
    const d = Math.abs(((note.old ? l.old : l.new) ?? Infinity) - note.end)
    if (d < distance || best === null) { best = [hi, li]; distance = d }
  }))
  return best
}

/** Whether the server takes notes in the job's current state (`jobs/diff.rs` `send_notes`) */
export function canSendNotes(job: Job): boolean {
  if (job.guardrail || job.byHand || job.stage === 'backlog' || job.stage === 'analysis' || job.stage === 'planning' || job.state === 'question') return false
  return job.state !== 'running' || job.stage === 'development'
}
