// Project job memory helpers (same limits as the server)
import type { NoteKind, NoteStatus, Project, QueueState, WaitReason } from '@/api'

export const NOTE_KINDS: NoteKind[] = ['pitfall', 'decision', 'summary', 'reuse', 'review_finding', 'test_finding']
export const NOTE_STATUSES: NoteStatus[] = ['active', 'suspect', 'retired', 'superseded']

/** Character limit of note text (server: `NoteKind::limit`) */
export const KIND_LIMIT: Record<NoteKind, number> = {
  pitfall: 400, decision: 400, summary: 300, reuse: 400, review_finding: 400, test_finding: 400,
}

export const kindLabelKey = (k: NoteKind) => `memory.kinds.${k}`
export const statusLabelKey = (s: NoteStatus) => `memory.statuses.${s}`
export const queueStateKey = (s: QueueState) => `memory.queue.states.${s}`
export const waitReasonKey = (r: WaitReason) => `memory.wait.${r}`

export const KIND_TONE: Record<NoteKind, string> = {
  pitfall: 'border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400',
  decision: 'border-sky-500/40 bg-sky-500/10 text-sky-700 dark:text-sky-400',
  summary: 'bg-muted/50 text-muted-foreground',
  reuse: 'border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400',
  review_finding: 'border-violet-500/40 bg-violet-500/10 text-violet-700 dark:text-violet-400',
  test_finding: 'border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-400',
}

export const STATUS_TONE: Record<NoteStatus, string> = {
  active: 'border-green-500/40 bg-green-500/10 text-green-700 dark:text-green-400',
  suspect: 'border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400',
  retired: 'bg-muted/50 text-muted-foreground',
  superseded: 'bg-muted/50 text-muted-foreground',
}

/** Server default if an old project response has no `memory` */
export const memoryEnabled = (p: Project) => p.pipeline.memory?.enabled ?? true

/** `repo:path` (path only for the main repo) */
export const fileLabel = (f: { repo: string; path: string }) => (f.repo === '.' ? f.path : `${f.repo}:${f.path}`)

/** Kinds of notes extracted from the project (server: `seed::KINDS`) */
export const SEED_KINDS: NoteKind[] = ['decision', 'pitfall', 'reuse', 'review_finding']

/** `doc:repo:path@blob` → path, `pr:repo#12` → `PR #12`, `commit:repo:sha` → short sha (with subrepo prefix) */
export function sourceLabel(ref: string): string {
  const m = /^(doc|commit):([^:]+):(.+)$/.exec(ref) ?? /^(pr):(.+)#(\d+)$/.exec(ref)
  if (!m) return ref
  const [, type, repo, rest] = m as unknown as [string, string, string, string]
  const text = type === 'doc' ? rest.replace(/@[0-9a-f]+$/, '') : type === 'pr' ? `PR #${rest}` : rest.slice(0, 7)
  return repo === '.' ? text : `${repo}: ${text}`
}
