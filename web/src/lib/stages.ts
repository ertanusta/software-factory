// Stage list: the Test stage shows if the setting is on or the project has a job in Test / with test history;
// the Chain stage shows if a chain is defined or the project has a job in Chain / with chain history.
import type { Job, PipelineSettings, Stage } from '@/api/types'

export function visibleStages(pipeline: Pick<PipelineSettings, 'testStageEnabled' | 'chain'> | null | undefined, jobs: Job[]): Stage[] {
  const test = !!pipeline?.testStageEnabled || jobs.some(j => j.stage === 'test' || j.checks?.some(c => c.stage === 'test'))
  const chain = (pipeline?.chain?.length ?? 0) > 0 || jobs.some(j => j.stage === 'chain' || j.checks?.some(c => c.stage === 'chain'))
  return ['backlog', 'analysis', 'planning', 'development', ...(test ? ['test' as const] : []), ...(chain ? ['chain' as const] : []), 'done']
}

/** The last test of this round found no failures but left items untested: the user decides */
export function untestedItems(job: Job): { what: string; why: string }[] {
  const c = job.checks?.[job.checks.length - 1]
  return job.stage === 'test' && job.state === 'approval' && c?.stage === 'test' && c.round === (job.fixRounds ?? 0) && c.passed ? c.untested ?? [] : []
}

/** The server's `Action::Rework` condition: in Test or Chain, pending (blocked/waiting/approval) and the last run of this round failed or left items untested. */
export function canRework(job: Job): boolean {
  const c = job.checks?.[job.checks.length - 1]
  return (job.stage === 'test' || job.stage === 'chain') && ['blocked', 'waiting', 'approval'].includes(job.state)
    && !!c && c.stage === job.stage && c.round === (job.fixRounds ?? 0) && (!c.passed || !!untestedItems(job).length)
}

/** Job stopped in the chain: "Retry" reruns the same node (`Unblock` on the server). */
export function canRetryNode(job: Job): boolean {
  return job.stage === 'chain' && ['blocked', 'failed'].includes(job.state)
}
