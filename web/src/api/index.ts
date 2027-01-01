import type {
  Approval, AppSettings, BrowserStatus, CreateJobInput, Job, SlotLease, SlotView, Stage, TranscriptItem, UpdateJobInput, ClaudeFile, ClaudeFiles, ContextBudget, MemoryLintReport, MemoryGuardStatus, MemoryAudit, MemoryModelsStatus, UpdateStatus, EvalReport, CreateProjectInput, DirListing, ExternalItem, ExternalScope, HomeInfo, IntegrationInput,
  IntegrationUpdate, PathInspection, Project, ProjectDoc, DocRefreshStatus, Unmerged, RemoteConfigView, ResourceReport, SkillImportResult, UpdateProjectInput, Usage, JobDiff, ReviewNote,
  JobMemory, ModelCatalog, MemoryHealth, MemoryNote, MemoryNotesParams, MemoryProposals, MemoryQueue, MemoryQueueItem, MemorySearchParams, MemoryTerm,
  NoteInput, NotePatch, ProposalAction, ScoredNote, SeedProposal, SeedView, TermInput, WikiPage,
} from './types'
import { ApiError } from './types'
import { t } from '@/i18n'

export * from './types'

async function req<T>(method: string, url: string, body?: unknown): Promise<T> {
  let res: Response
  try {
    res = await fetch(url, {
      method,
      headers: body ? { 'Content-Type': 'application/json' } : undefined,
      body: body ? JSON.stringify(body) : undefined,
    })
  } catch {
    throw new ApiError(t('app.offlineError'), 'offline', 0)
  }
  if (res.status === 204) return undefined as T
  if (!res.ok) {
    const err = await res.json().catch(() => ({}))
    throw new ApiError(err.message ?? res.statusText, err.code ?? 'http_error', res.status)
  }
  return res.json()
}

const q = (p: string) => encodeURIComponent(p)

/** `?a=b&c=d,e` from the non-empty query parameters */
function qs(params: Record<string, string | number | string[] | undefined>): string {
  const parts = Object.entries(params)
    .map(([k, v]) => [k, Array.isArray(v) ? v.join(',') : v == null ? '' : String(v)] as const)
    .filter(([, v]) => v !== '')
    .map(([k, v]) => `${k}=${q(v)}`)
  return parts.length ? `?${parts.join('&')}` : ''
}

export const api = {
  settings: () => req<AppSettings>('GET', '/api/settings'),
  usage: () => req<Usage>('GET', '/api/usage'),
  /** Headless browser status and install for the Test stage ("Install" / "Retry") */
  browserStatus: () => req<BrowserStatus>('GET', '/api/system/browser'),
  installBrowser: () => req<BrowserStatus>('POST', '/api/system/browser/install'),
  /** Local models of memory search */
  memoryModels: () => req<MemoryModelsStatus>('GET', '/api/system/memory-models'),
  installMemoryModels: () => req<MemoryModelsStatus>('POST', '/api/system/memory-models/install'),
  updateStatus: () => req<UpdateStatus>('GET', '/api/system/update'),
  /** Asks GitHub for the latest release */
  checkUpdate: () => req<UpdateStatus>('POST', '/api/system/update/check'),
  /** Downloads and installs the latest release, then the server restarts itself */
  installUpdate: () => req<UpdateStatus>('POST', '/api/system/update'),
  updateSettings: (input: Partial<AppSettings>) => req<AppSettings>('PUT', '/api/settings', input),
  models: () => req<ModelCatalog>('GET', '/api/models'),
  refreshModels: () => req<ModelCatalog>('POST', '/api/models/refresh'),
  home: () => req<HomeInfo>('GET', '/api/fs/home'),
  list: (path: string) => req<DirListing>('GET', `/api/fs/list?path=${q(path)}`),
  inspect: (path: string) => req<PathInspection>('GET', `/api/fs/inspect?path=${q(path)}`),
  listProjects: () => req<Project[]>('GET', '/api/projects'),
  getProject: (id: string) => req<Project>('GET', `/api/projects/${id}`),
  createProject: (input: CreateProjectInput) => req<Project>('POST', '/api/projects', input),
  setAutonomous: (id: string, enabled: boolean) => req<Project>('PUT', `/api/projects/${id}/autonomous`, { enabled }),
  updateProject: (id: string, input: UpdateProjectInput) => req<Project>('PATCH', `/api/projects/${id}`, input),
  /** ssh/credential settings the repos use for remote operations (secret parts masked) */
  /** `reveal`: this repo's values are returned unmasked (in this response only) */
  remoteConfig: (id: string, reveal?: string) =>
    req<RemoteConfigView[]>('GET', `/api/projects/${id}/remote-config${reveal ? `?reveal=${q(reveal)}` : ''}`),
  /** Approves the shown list: 409 if the list changed meanwhile; `revealed` required if an entry is masked */
  approveRemoteConfig: (id: string, repo: string, fingerprints: string[], revealed: boolean) =>
    req<RemoteConfigView[]>('POST', `/api/projects/${id}/remote-config/approve`, { repo, fingerprints, revealed }),
  rescanGit: (id: string) => req<Project>('POST', `/api/projects/${id}/git/rescan`),
  resources: (id: string) => req<ResourceReport>('GET', `/api/projects/${id}/resources`),
  analyze: (id: string) => req<Project>('POST', `/api/projects/${id}/analyze`),
  unmerged: (id: string) => req<Unmerged[]>('GET', `/api/projects/${id}/unmerged`),
  docRefresh: (id: string) => req<DocRefreshStatus>('GET', `/api/projects/${id}/doc-refresh`),
  getDoc: (id: string) => req<ProjectDoc>('GET', `/api/projects/${id}/doc`),
  claudeFiles: (id: string) => req<ClaudeFiles>('GET', `/api/projects/${id}/claude`),
  contextBudget: (id: string) => req<ContextBudget>('GET', `/api/projects/${id}/context-budget`),
  memoryLint: (id: string) => req<MemoryLintReport>('GET', `/api/projects/${id}/memory-lint`),
  memoryGuard: (id: string) => req<MemoryGuardStatus>('GET', `/api/projects/${id}/memory-guard`),
  memoryAudit: (id: string) => req<MemoryAudit | null>('GET', `/api/projects/${id}/memory-audit`),
  startMemoryAudit: (id: string) => req<MemoryAudit>('POST', `/api/projects/${id}/memory-audit`),
  applyProposal: (id: string, pid: string, acceptLoss = false) =>
    req<MemoryAudit>('POST', `/api/projects/${id}/memory-audit/proposals/${pid}/apply`, { acceptLoss }),
  evalReport: (id: string) => req<EvalReport>('GET', `/api/projects/${id}/eval`),
  rejectProposal: (id: string, pid: string) => req<MemoryAudit>('POST', `/api/projects/${id}/memory-audit/proposals/${pid}/reject`),
  setMemoryGuard: (id: string, enabled: boolean) => req<MemoryGuardStatus>('PUT', `/api/projects/${id}/memory-guard`, { enabled }),
  readClaudeFile: (id: string, path: string) => req<ProjectDoc>('GET', `/api/projects/${id}/claude/file?path=${q(path)}`),
  writeClaudeFile: (id: string, path: string, content: string, create = false, encoding?: 'base64') =>
    req<ClaudeFile>('PUT', `/api/projects/${id}/claude/file`, { path, content, create, encoding }),
  importSkill: (id: string, url: string, opts: { name?: string; overwrite?: boolean } = {}) =>
    req<SkillImportResult>('POST', `/api/projects/${id}/claude/skills/import`, { url, ...opts }),
  deleteSkill: (id: string, name: string) => req<void>('DELETE', `/api/projects/${id}/claude/skills/${q(name)}`),
  deleteClaudeFile: (id: string, path: string) => req<void>('DELETE', `/api/projects/${id}/claude/file?path=${q(path)}`),
  readMemoryFile: (id: string, name: string) => req<ProjectDoc>('GET', `/api/projects/${id}/auto-memory/file?name=${q(name)}`),
  /** Backs up under `~/.softwarefactory` first; 409 if `original` has changed since it was opened */
  writeMemoryFile: (id: string, name: string, content: string, original?: string) =>
    req<{ path: string; backup: string }>('PUT', `/api/projects/${id}/auto-memory/file`, { name, content, original }),
  /** Global `~/.claude/CLAUDE.md`, read only */
  readGlobalFile: (path: string) => req<ProjectDoc>('GET', `/api/claude-global/file?path=${q(path)}`),

  createIntegration: (id: string, input: IntegrationInput) => req<Project>('POST', `/api/projects/${id}/integrations`, input),
  updateIntegration: (id: string, iid: string, input: IntegrationUpdate) => req<Project>('PATCH', `/api/projects/${id}/integrations/${iid}`, input),
  deleteIntegration: (id: string, iid: string) => req<Project>('DELETE', `/api/projects/${id}/integrations/${iid}`),
  checkIntegration: (id: string, iid: string) => req<Project>('POST', `/api/projects/${id}/integrations/${iid}/check`),
  integrationScopes: (id: string, iid: string) => req<ExternalScope[]>('GET', `/api/projects/${id}/integrations/${iid}/scopes`),
  integrationItems: (id: string, iid: string, scope?: string) =>
    req<ExternalItem[]>('GET', `/api/projects/${id}/integrations/${iid}/items${scope ? `?scope=${q(scope)}` : ''}`),

  listJobs: (id: string) => req<Job[]>('GET', `/api/projects/${id}/jobs`),
  createJob: (id: string, input: CreateJobInput) => req<Job>('POST', `/api/projects/${id}/jobs`, input),
  getJob: (id: string, jobId: string) => req<Job>('GET', `/api/projects/${id}/jobs/${jobId}`),
  updateJob: (id: string, jobId: string, input: UpdateJobInput) => req<Job>('PATCH', `/api/projects/${id}/jobs/${jobId}`, input),
  /** The user's own notes; jobs come without them */
  userNotes: (id: string, jobId: string) => req<{ text: string }>('GET', `/api/projects/${id}/jobs/${jobId}/user-notes`),
  saveUserNotes: (id: string, jobId: string, text: string) => req<void>('PUT', `/api/projects/${id}/jobs/${jobId}/user-notes`, { text }),
  approvals: (id: string, jobId: string) => req<Approval[]>('GET', `/api/projects/${id}/jobs/${jobId}/approvals`),
  deleteJob: (id: string, jobId: string) => req<void>('DELETE', `/api/projects/${id}/jobs/${jobId}`),
  answerJob: (id: string, jobId: string, answers: { id: string; answer: string[] }[]) =>
    req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/answer`, { answers }),
  /** Free message from the chat: forwarded to the running agent; on a stopped job the session resumes with it */
  messageJob: (id: string, jobId: string, text: string) => req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/message`, { text }),
  decidePermission: (id: string, jobId: string, requestId: string, decision: 'once' | 'always' | 'deny') =>
    req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/permission`, { id: requestId, decision }),
  decideQuarantine: (id: string, jobId: string, noteId: string, action: 'forward' | 'dismiss', key: string) =>
    req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/quarantine/${q(noteId)}`, { action, key }),
  decideGuardrail: (id: string, jobId: string, runId: string, action: 'approve' | 'revert', force = false) =>
    req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/guardrail/${q(runId)}`, force ? { action, force } : { action }),
  approveJob: (id: string, jobId: string) => req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/approve`),
  moveJob: (id: string, jobId: string, stage: Stage) => req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/move`, { stage }),
  /** Decision on a split proposal: the source job is the first element, then the new jobs */
  splitJob: (id: string, jobId: string, split: boolean) => req<Job[]>('POST', `/api/projects/${id}/jobs/${jobId}/split`, { split }),
  /** Starts the fix round after a failed test (the job goes back to development) */
  jobDiff: (id: string, jobId: string) => req<JobDiff>('GET', `/api/projects/${id}/jobs/${jobId}/diff`),
  sendDiffNotes: (id: string, jobId: string, notes: ReviewNote[]) => req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/notes`, { notes }),
  reworkJob: (id: string, jobId: string) => req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/rework`),
  unblockJob: (id: string, jobId: string) => req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/unblock`),
  startJob: (id: string, jobId: string) => req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/start`),
  stopJob: (id: string, jobId: string) => req<Job>('POST', `/api/projects/${id}/jobs/${jobId}/stop`),
  transcript: (id: string, jobId: string, limit = 200) =>
    req<TranscriptItem[]>('GET', `/api/projects/${id}/jobs/${jobId}/transcript?limit=${limit}`),
  /** Links the job to an external record (the server verifies the record with the provider) */
  linkExternal: (id: string, jobId: string, body: { integrationId: string; scope: string; itemId: string; key: string }) =>
    req<Job>('PUT', `/api/projects/${id}/jobs/${jobId}/external`, body),
  unlinkExternal: (id: string, jobId: string) => req<Job>('DELETE', `/api/projects/${id}/jobs/${jobId}/external`),
  // ---------- project job memory ----------
  memorySearch: (id: string, p: MemorySearchParams) =>
    req<ScoredNote[]>('GET', `/api/projects/${id}/memory/search${qs({ q: p.q?.trim(), files: p.files, kinds: p.kinds, status: p.status })}`),
  memoryNotes: (id: string, p: MemoryNotesParams = {}) =>
    req<MemoryNote[]>('GET', `/api/projects/${id}/memory/notes${qs({ status: p.status, kind: p.kind, job: p.job, limit: p.limit })}`),
  createNote: (id: string, input: NoteInput) => req<MemoryNote>('POST', `/api/projects/${id}/memory/notes`, input),
  updateNote: (id: string, nid: number, patch: NotePatch) => req<MemoryNote>('PATCH', `/api/projects/${id}/memory/notes/${nid}`, patch),
  deleteNote: (id: string, nid: number) => req<void>('DELETE', `/api/projects/${id}/memory/notes/${nid}`),
  restoreNote: (id: string, nid: number) => req<MemoryNote>('POST', `/api/projects/${id}/memory/notes/${nid}/restore`),
  memoryQueue: (id: string) => req<MemoryQueue>('GET', `/api/projects/${id}/memory/queue`),
  retryDistill: (id: string, jobId: string) => req<MemoryQueueItem>('POST', `/api/projects/${id}/memory/queue/${q(jobId)}/retry`),
  memoryBackfill: (id: string, action: 'start' | 'pause') => req<MemoryQueue>('POST', `/api/projects/${id}/memory/backfill`, { action }),
  memoryGlossary: (id: string) => req<MemoryTerm[]>('GET', `/api/projects/${id}/memory/glossary`),
  createTerm: (id: string, input: TermInput) => req<MemoryTerm>('POST', `/api/projects/${id}/memory/glossary`, input),
  updateTerm: (id: string, tid: number, input: TermInput) => req<MemoryTerm>('PATCH', `/api/projects/${id}/memory/glossary/${tid}`, input),
  deleteTerm: (id: string, tid: number) => req<void>('DELETE', `/api/projects/${id}/memory/glossary/${tid}`),
  memoryProposals: (id: string) => req<MemoryProposals>('GET', `/api/projects/${id}/memory/proposals`),
  decideProposal: (id: string, nid: number, action: ProposalAction) => req<void>('POST', `/api/projects/${id}/memory/proposals/${nid}`, { action }),
  undoRule: (id: string, nid: number) => req<{ ruleRemoved: boolean }>('POST', `/api/projects/${id}/memory/rules/${nid}/undo`),
  /** If `limit` is given, new sources are counted too (the PR list is read from the provider) */
  memorySeed: (id: string, limit?: number) => req<SeedView>('GET', `/api/projects/${id}/memory/seed${limit ? `?estimate=true&limit=${limit}` : ''}`),
  startSeed: (id: string, body: { docs: boolean; git: boolean; limit: number }) => req<SeedView>('POST', `/api/projects/${id}/memory/seed`, body),
  seedAction: (id: string, action: 'pause' | 'resume') => req<SeedView>('POST', `/api/projects/${id}/memory/seed/${action}`),
  dismissSeed: (id: string) => req<void>('POST', `/api/projects/${id}/memory/seed/dismiss`),
  retrySeed: (id: string, pid: number) => req<SeedView>('POST', `/api/projects/${id}/memory/seed/packages/${pid}/retry`),
  seedProposals: (id: string) => req<SeedProposal[]>('GET', `/api/projects/${id}/memory/seed/proposals`),
  updateSeed: (id: string, nid: number, patch: NotePatch) => req<SeedProposal>('PATCH', `/api/projects/${id}/memory/seed/proposals/${nid}`, patch),
  decideSeed: (id: string, nid: number, action: 'approve' | 'discard') => req<void>('POST', `/api/projects/${id}/memory/seed/proposals/${nid}`, { action }),
  bulkSeed: (id: string, action: 'approve' | 'discard', ids: number[]) => req<{ applied: number }>('POST', `/api/projects/${id}/memory/seed/proposals/bulk`, { action, ids }),
  wikiPages: (id: string) => req<WikiPage[]>('GET', `/api/projects/${id}/memory/wiki`),
  undoWikiPage: (id: string, pid: number) => req<WikiPage[]>('POST', `/api/projects/${id}/memory/wiki/${pid}/undo`),
  deleteWikiPage: (id: string, pid: number) => req<void>('DELETE', `/api/projects/${id}/memory/wiki/${pid}`),
  memoryHealth: (id: string) => req<MemoryHealth>('GET', `/api/projects/${id}/memory/health`),
  jobMemory: (id: string, jobId: string) => req<JobMemory>('GET', `/api/projects/${id}/jobs/${jobId}/memory`),
  redistill: (id: string, jobId: string) => req<MemoryQueueItem>('POST', `/api/projects/${id}/jobs/${jobId}/memory/redistill`),

  listSlots: (id: string) => req<SlotView[]>('GET', `/api/projects/${id}/slots`),
  assignSlot: (id: string, slot: string, jobId: string) => req<SlotLease>('POST', `/api/projects/${id}/slots/${q(slot)}/assign`, { jobId }),
  slotChanges: (id: string, slot: string) => req<string[]>('GET', `/api/projects/${id}/slots/${q(slot)}/changes`),
  releaseSlot: (id: string, slot: string) => req<void>('POST', `/api/projects/${id}/slots/${q(slot)}/release`),

  /** Listens live to project changes on the server. If the connection drops, the browser reconnects itself. */
  subscribe(
    onProject: (p: Project) => void,
    onReconnect?: () => void,
    onJob?: (j: Job) => void,
    onTranscript?: (jobId: string, item: TranscriptItem) => void,
    onModels?: (c: ModelCatalog) => void,
    onUsage?: (u: Usage) => void,
  ): () => void {
    const es = new EventSource('/api/events')
    let wasOpen = false
    es.addEventListener('project', e => onProject(JSON.parse((e as MessageEvent).data)))
    es.addEventListener('job', e => onJob?.(JSON.parse((e as MessageEvent).data)))
    es.addEventListener('transcript', (e) => {
      const d = JSON.parse((e as MessageEvent).data) as { jobId: string; item: TranscriptItem }
      onTranscript?.(d.jobId, d.item)
    })
    es.addEventListener('models', e => onModels?.(JSON.parse((e as MessageEvent).data)))
    es.addEventListener('usage', e => onUsage?.(JSON.parse((e as MessageEvent).data)))
    es.onopen = () => {
      // Refresh the full list for events missed during the disconnect
      if (wasOpen) onReconnect?.()
      wasOpen = true
    }
    return () => es.close()
  },
}

export type Api = typeof api
