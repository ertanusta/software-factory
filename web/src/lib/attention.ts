// Which jobs wait for the user. The signature changes when there is something new to look at, so the same
// question is not announced twice.
import type { Job } from '@/api/types'

export type AttentionKind = 'permission' | 'question' | 'approval' | 'quarantine' | 'blocked' | 'failed' | 'done'
export interface Attention { kind: AttentionKind; signature: string }

export function attentionOf(job: Job): Attention | null {
  const make = (kind: AttentionKind, detail = '') => ({ kind, signature: `${kind}:${detail}` })
  if (job.permissions?.length) return make('permission', job.permissions.map(p => p.id).join())
  if (job.state === 'question') return make('question', job.questions.filter(q => !q.answer).map(q => q.id).join())
  if (job.state === 'approval') return make('approval', `${job.stage}:${job.fixRounds ?? 0}${job.stage === 'test' ? `:${job.checks?.length ?? 0}` : ''}`)
  if (job.state === 'blocked' || job.state === 'failed') return make(job.state, job.stage)
  const held = job.quarantine?.filter(q => q.state === 'pending') ?? []
  if (held.length) return make('quarantine', held.map(q => q.key).join())
  return job.stage === 'done' ? make('done') : null
}
