// What is typed on a card next to what the server has. Each field is compared with the value it was filled with
// (`base`), so a change made elsewhere is not undone by saving another field. No imports at run time: tested
// with plain node (`npm test`).
import type { Requirement, UpdateJobInput } from '@/api/types'
import type { JobDraft } from '@/lib/board'

export type Field = keyof JobDraft
const FIELDS: Field[] = ['title', 'kind', 'priority', 'text', 'criteria', 'repos', 'labels', 'runAnalysis', 'runPlanning']
const REQUEST: Field[] = ['text', 'criteria', 'repos']

export interface Edit {
  /** Server values the draft started from */
  base: JobDraft
  draft: JobDraft
}

const copy = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T
const clean = (d: JobDraft, f: Field): unknown =>
  f === 'title' || f === 'text' ? d[f].trim() : f === 'criteria' ? d.criteria.map(c => c.trim()).filter(Boolean) : d[f]
const same = (f: Field, a: JobDraft, b: JobDraft) => JSON.stringify(clean(a, f)) === JSON.stringify(clean(b, f))
function put<F extends Field>(to: JobDraft, f: F, from: JobDraft) { to[f] = copy(from[f]) }

export const startEdit = (server: JobDraft): Edit => ({ base: copy(server), draft: copy(server) })

/** Fields the user changed */
export const changedFields = (e: Edit): Field[] => FIELDS.filter(f => !same(f, e.draft, e.base))

/** Takes the server values of fields the user did not change. Returns those changed here and there, to
 * different values. */
export function rebase(e: Edit, server: JobDraft): Field[] {
  return FIELDS.filter((f) => {
    if (same(f, server, e.base)) return false
    if (!same(f, e.draft, e.base) && !same(f, e.draft, server)) return true
    put(e.base, f, server)
    put(e.draft, f, server)
    return false
  })
}

/** Ends a conflict: the typed value is sent at the next save, or the server's replaces it */
export function resolve(e: Edit, server: JobDraft, f: Field, mine: boolean) {
  put(e.base, f, server)
  if (!mine) put(e.draft, f, server)
}

/** The request to save the changed fields, without those that can no longer change; `null` if there are none */
export function patchOf(e: Edit, locked: Field[]): UpdateJobInput | null {
  const fields = changedFields(e).filter(f => !locked.includes(f))
  if (!fields.length) return null
  const out: Record<string, unknown> = {}
  for (const f of fields) {
    if (!REQUEST.includes(f)) out[f] = copy(clean(e.draft, f))
  }
  if (fields.some(f => REQUEST.includes(f))) {
    out.requirement = copy(Object.fromEntries(REQUEST.map(f => [f, clean(e.draft, f)]))) as unknown as Requirement
  }
  return out as UpdateJobInput
}

/** After a save: `sent` is now the server's; what was typed while the request ran stays a change */
export function saved(e: Edit, sent: JobDraft, server: JobDraft, locked: Field[]) {
  for (const f of FIELDS) {
    if (locked.includes(f)) continue
    if (same(f, e.draft, sent)) put(e.draft, f, server)
    put(e.base, f, server)
  }
}
