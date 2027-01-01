// Questions are split by the stage they were asked in: analysis questions in the Analysis tab, planning/development questions in the chat.
import type { Job, Question, Stage } from '@/api'
import { isCard } from '@/lib/board'
import { canRework } from '@/lib/stages'

export const questionStage = (q: Question): Stage => q.stage ?? 'analysis'
export const analysisQuestions = (job: Job) => job.questions.filter(q => questionStage(q) === 'analysis')
/** Job waiting for the user's answer: question or command permission */
export const needsAnswer = (job: Job) => job.state === 'question' || !!job.permissions?.length
/** Tab where the answer is given: permissions and planning/development questions are in the chat */
export const answerTab = (job: Job) => (job.permissions?.length || job.stage !== 'analysis' ? 'chat' : 'analysis')

/** Tab to open when a job is selected: wherever the pending answer/decision is given */
export function defaultTab(job: Job): string {
  if (isCard(job)) return 'details'
  if (needsAnswer(job)) return answerTab(job)
  // Guardrail audit and quarantine cards are in the chat
  if (job.guardrail || job.quarantine?.some(e => e.state === 'pending')) return 'chat'
  // The split decision card is in the chat
  if (job.state === 'approval' && job.splitProposal?.length) return 'chat'
  // The report of the test decides what happens next
  if (job.stage === 'test' && canRework(job)) return 'test'
  if (job.stage === 'analysis') return 'analysis'
  if (job.stage === 'planning' && job.tasks.length) return 'plan'
  return analysisQuestions(job).length ? 'analysis' : 'chat'
}
