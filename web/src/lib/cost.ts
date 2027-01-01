// Cost and token totals. The only source is sessions (job → stage → task).
import type { AgentSession, Job, Stage } from '@/api/types'

export type CostSum = { cost: number; input: number; output: number; cacheRead: number; cacheWrite: number; sessions: number }

const STAGES: Stage[] = ['backlog', 'analysis', 'planning', 'development', 'test', 'chain', 'done']

export function emptySum(): CostSum {
  return { cost: 0, input: 0, output: 0, cacheRead: 0, cacheWrite: 0, sessions: 0 }
}

function add(sum: CostSum, s: AgentSession) {
  sum.cost += s.costUsd ?? 0
  sum.input += s.usage?.input ?? 0
  sum.output += s.usage?.output ?? 0
  sum.cacheRead += s.usage?.cacheRead ?? 0
  sum.cacheWrite += s.usage?.cacheWrite ?? 0
  sum.sessions += 1
}

/** Total tokens (input + output + cache read/write) */
export function totalTokens(s: CostSum): number {
  return s.input + s.output + s.cacheRead + s.cacheWrite
}

export function sumSessions(sessions: AgentSession[]): CostSum {
  const sum = emptySum()
  for (const s of sessions) add(sum, s)
  return sum
}

/** Development sessions by task; (old) sessions with unknown task go under ''. */
export function byTask(job: Pick<Job, 'sessions'>): Record<string, CostSum> {
  const out: Record<string, CostSum> = {}
  for (const s of job.sessions) {
    if (s.stage !== 'development') continue
    const key = s.taskKey ?? ''
    add((out[key] ??= emptySum()), s)
  }
  return out
}

export function byStage(job: Pick<Job, 'sessions'>): Record<Stage, CostSum> {
  const out = Object.fromEntries(STAGES.map((st) => [st, emptySum()])) as Record<Stage, CostSum>
  for (const s of job.sessions) add(out[s.stage], s)
  return out
}
