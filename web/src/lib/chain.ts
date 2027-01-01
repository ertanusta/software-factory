// Pure helpers for chain nodes: new node, client-side validation (mirror of the server rules:
// server/src/jobs/chain.rs::validate), target label and node name.
import { PR_STATES, type ChainNode, type CheckRun, type Job, type PipelineSettings, type Target } from '@/api'
import { t } from '@/i18n'

export type NewNodeType = 'prompt' | 'script' | 'merge' | 'openPr' | 'wait'

// The server sends a kind/target this version doesn't recognize as raw (e.g. `{ type: 'deploy', … }`)
const KNOWN_KINDS: readonly string[] = ['prompt', 'script', 'merge', 'openPr', 'wait']
const KNOWN_TARGETS: readonly string[] = ['next', 'node', 'development', 'done', 'stop']

/** Kind to display: unrecognized kind is 'unsupported' */
export function kindOf(n: ChainNode): NewNodeType | 'unsupported' {
  return KNOWN_KINDS.includes(n.kind.type) ? (n.kind.type as NewNodeType) : 'unsupported'
}

export function isKnownTarget(tg: Target): boolean {
  return KNOWN_TARGETS.includes(tg.kind)
}

function newId(chain: ChainNode[]): string {
  const chars = 'abcdefghijklmnopqrstuvwxyz0123456789'
  for (;;) {
    let id = 'n-'
    for (let i = 0; i < 6; i++) id += chars[Math.floor(Math.random() * chars.length)]
    if (!chain.some(n => n.id === id)) return id
  }
}

export function newNode(type: NewNodeType, chain: ChainNode[]): ChainNode {
  const kind: ChainNode['kind'] =
    type === 'prompt' ? { type: 'prompt', prompt: '', model: null, effort: null, allowedCommands: [] }
      : type === 'script' ? { type: 'script', command: '', timeoutMinutes: 10 }
        : type === 'merge' ? { type: 'merge', targetBranch: '', push: true }
          : type === 'openPr' ? { type: 'openPr', targetBranch: '', draft: false }
            : {
                type: 'wait',
                source: 'prState',
                rules: [{ value: 'approved', target: { kind: 'next' } }, { value: 'changes_requested', target: { kind: 'development' } }],
                timeoutHours: null,
              }
  const onFail: Target = type === 'wait' ? { kind: 'stop' } : { kind: 'development' }
  return { id: newId(chain), name: '', kind, onPass: { kind: 'next' }, onFail }
}

const BRANCH_RE = /^[A-Za-z0-9._/-]{1,100}$/
const ID_RE = /^[a-z0-9-]{1,40}$/
const MAX_NODES = 20
const MAX_PROMPT = 20000
const MAX_COMMAND = 2000
const MAX_ALLOWED = 20
const MAX_ALLOWED_CHARS = 200
export const MAX_WAIT_RULES = 10
/** An allowed command prefix goes into `Bash(<prefix>:*)`: these characters are forbidden (same as server) */
const ALLOWED_FORBIDDEN = /[\n\r(),"'*]/

/** Same normalization of allowed commands as the server: trim, drop trailing `:*`, drop empties */
export function normalizeAllowed(cmds: string[]): string[] {
  return cmds.map(c => c.trim().replace(/:\*$/, '').trim()).filter(Boolean)
}

/** A node's exit targets (on Wait also the rule targets) */
function targetsOf(n: ChainNode): Target[] {
  const out = [n.onPass, n.onFail]
  if (n.kind.type === 'wait') out.push(...n.kind.rules.map(r => r.target))
  return out
}

/** Edges of the node at index i (only Next / node targets); a Wait node pauses for an external
 *  event, so a loop through it isn't infinite: its edges are not counted */
function edges(chain: ChainNode[], i: number): number[] {
  const out: number[] = []
  if (chain[i].kind.type === 'wait') return out
  for (const tg of [chain[i].onPass, chain[i].onFail]) {
    if (tg.kind === 'next' && i + 1 < chain.length) out.push(i + 1)
    if (tg.kind === 'node') {
      const j = chain.findIndex(n => n.id === tg.id)
      if (j >= 0) out.push(j)
    }
  }
  return out
}

/** Node indexes in a cycle (cycles through Wait don't count) */
function cycleNodes(chain: ChainNode[]): number[] {
  const color = chain.map(() => 0) // 0 white, 1 gray, 2 black
  const stack: number[] = []
  const dfs = (i: number): number[] | null => {
    color[i] = 1
    stack.push(i)
    for (const j of edges(chain, i)) {
      if (color[j] === 1) return stack.slice(stack.indexOf(j))
      if (color[j] === 0) {
        const c = dfs(j)
        if (c) return c
      }
    }
    stack.pop()
    color[i] = 2
    return null
  }
  for (let i = 0; i < chain.length; i++) {
    if (color[i] === 0) {
      const c = dfs(i)
      if (c) return c
    }
  }
  return []
}

/** Node id → error text (first error). Empty object = the chain can be saved. */
export function chainErrors(chain: ChainNode[]): Record<string, string> {
  const errs: Record<string, string> = {}
  const set = (id: string, msg: string) => { if (!errs[id]) errs[id] = msg }
  const ids = chain.map(n => n.id)
  if (chain.length > MAX_NODES && chain.length) set(chain[chain.length - 1]!.id, t('pipeline.chainErr.tooMany', { n: MAX_NODES }))
  chain.forEach((n, i) => {
    if (!ID_RE.test(n.id) || ids.indexOf(n.id) !== i) set(n.id, t('pipeline.chainErr.id'))
  })
  for (const n of chain) {
    const name = n.name.trim()
    if (!name || name.length > 60) set(n.id, t('pipeline.chainErr.name'))
    const k = n.kind
    if (kindOf(n) === 'unsupported') set(n.id, t('pipeline.chainErr.unsupported'))
    if (k.type === 'prompt') {
      if (!k.prompt.trim()) set(n.id, t('pipeline.chainErr.prompt'))
      if (k.prompt.length > MAX_PROMPT) set(n.id, t('pipeline.chainErr.promptLong', { n: MAX_PROMPT }))
      const cmds = normalizeAllowed(k.allowedCommands)
      if (cmds.length > MAX_ALLOWED) set(n.id, t('pipeline.chainErr.allowedMany', { n: MAX_ALLOWED }))
      const bad = cmds.find(c => c.length > MAX_ALLOWED_CHARS || ALLOWED_FORBIDDEN.test(c))
      if (bad) set(n.id, t('pipeline.chainErr.allowedBad', { c: bad }))
    }
    if (k.type === 'script') {
      if (!k.command.trim()) set(n.id, t('pipeline.chainErr.command'))
      if (k.command.trim().length > MAX_COMMAND) set(n.id, t('pipeline.chainErr.commandLong', { n: MAX_COMMAND }))
      if (!Number.isInteger(k.timeoutMinutes) || k.timeoutMinutes < 1 || k.timeoutMinutes > 120) set(n.id, t('pipeline.chainErr.timeout'))
    }
    if (k.type === 'merge') {
      const b = k.targetBranch.trim()
      if (b && (!BRANCH_RE.test(b) || b.startsWith('-') || b.includes('..'))) set(n.id, t('pipeline.chainErr.branch'))
    }
    if (k.type === 'openPr') {
      const b = k.targetBranch.trim()
      if (b && (!BRANCH_RE.test(b) || b.startsWith('-') || b.includes('..'))) set(n.id, t('pipeline.chainErr.branch'))
    }
    if (k.type === 'wait') {
      if (k.rules.length < 1 || k.rules.length > MAX_WAIT_RULES) set(n.id, t('pipeline.chainErr.rules', { n: MAX_WAIT_RULES }))
      const seen = new Set<string>()
      for (const r of k.rules) {
        const v = r.value.trim().toLowerCase()
        if (!v || v.length > 100) set(n.id, t('pipeline.chainErr.ruleValue'))
        if (k.source === 'prState' && !(PR_STATES as readonly string[]).includes(v)) set(n.id, t('pipeline.chainErr.prValue', { v: r.value }))
        if (seen.has(v)) set(n.id, t('pipeline.chainErr.dupValue', { v: r.value }))
        seen.add(v)
      }
      const h = k.timeoutHours
      if (h != null && (!Number.isInteger(h) || h < 1 || h > 720)) set(n.id, t('pipeline.chainErr.timeoutHours'))
    }
    if (n.onPass.kind === 'development' && n.kind.type !== 'wait') set(n.id, t('pipeline.chainErr.passDev'))
    for (const tg of targetsOf(n)) {
      if (!isKnownTarget(tg)) set(n.id, t('pipeline.chainErr.targetUnsupported'))
      if (tg.kind === 'node' && !ids.includes(tg.id)) set(n.id, t('pipeline.chainErr.target'))
    }
  }
  for (const i of cycleNodes(chain)) set(chain[i].id, t('pipeline.chainErr.cycle'))
  return errs
}

export function targetLabel(tg: Target, chain: ChainNode[]): string {
  if (tg.kind === 'node') {
    const n = chain.find(x => x.id === tg.id)
    return n ? (n.name.trim() || tg.id) : `? ${tg.id}`
  }
  if (!isKnownTarget(tg)) return t('pipeline.chainTargets.unsupported', { k: tg.kind })
  return t(`pipeline.chainTargets.${tg.kind}`)
}

/** One-line summary of Wait rules: "approved → Next step · changes_requested → Development" */
export function ruleSummary(n: ChainNode, chain: ChainNode[]): string {
  if (n.kind.type !== 'wait') return ''
  const src = n.kind.source
  return n.kind.rules
    .map(r => `${src === 'prState' ? prStateLabel(r.value) : r.value} → ${targetLabel(r.target, chain)}`)
    .join(' · ')
}

/** Readable name of a PR status (unrecognized value as is) */
export function prStateLabel(v: string): string {
  return (PR_STATES as readonly string[]).includes(v) ? t(`pipeline.prStates.${v}`) : v
}

/** Node name: if not in the chain (chain changed), the name stored in the job's last run, else the id */
export function nodeName(pipeline: PipelineSettings | undefined, id?: string | null, checks?: CheckRun[]): string | null {
  if (!id) return null
  const n = pipeline?.chain?.find(x => x.id === id)
  if (n) return n.name
  const saved = [...(checks ?? [])].reverse().find(c => c.node === id && c.nodeName)?.nodeName
  return saved ?? id
}

/** Is an agentless node (Script/Merge etc.) running: "Step running" instead of "Claude is working" */
export function runsWithoutAgent(job: Job, pipeline: PipelineSettings | undefined): boolean {
  if (job.state !== 'running' || job.stage !== 'chain') return false
  const n = pipeline?.chain?.find(x => x.id === job.chainNode)
  return !n || n.kind.type !== 'prompt'
}

/** Status label of the job */
export function stateLabel(job: Job, pipeline: PipelineSettings | undefined): string {
  if (job.stage === 'backlog') return t('jobs.stages.backlog')
  if (job.byHand) return t('jobs.card.byHand')
  return runsWithoutAgent(job, pipeline) ? t('jobs.stepRunning') : t(`jobs.states.${job.state}`)
}
