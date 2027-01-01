import type { Job, TaskSummary } from '@/api'

/** Plain summaries of all tasks of the job in one list */
export function summaryItems(job: Job): TaskSummary {
  const all = job.tasks.flatMap(x => (x.summary ? [x.summary] : []))
  return { changes: all.flatMap(s => s.changes), checks: all.flatMap(s => s.checks), cautions: all.flatMap(s => s.cautions) }
}

export const hasSummary = (job: Job) => job.tasks.some(x => x.summary)
