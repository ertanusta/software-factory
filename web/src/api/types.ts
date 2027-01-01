// Contract that matches the Rust backend (`server/src/model.rs`) exactly.
// Endpoints:
//   GET   /api/fs/home                  -> HomeInfo
//   GET   /api/fs/list?path=...         -> DirListing
//   GET   /api/fs/inspect?path=...      -> PathInspection
//   GET   /api/projects                 -> Project[]
//   POST  /api/projects                 -> Project       (body: CreateProjectInput), also starts analysis
//   GET   /api/projects/:id             -> Project
//   PATCH /api/projects/:id             -> Project       (body: UpdateProjectInput)
//   POST  /api/projects/:id/git/rescan  -> Project
//   POST  /api/projects/:id/analyze     -> Project       (restarts the analysis)
//   GET   /api/projects/:id/doc         -> ProjectDoc    (PROJECT.md)
//   GET   /api/events                   -> SSE, "project" event: Project

export interface HomeInfo {
  home: string
  suggestedRoot: string | null
  separator: '/' | '\\'
}

export interface DirEntry {
  name: string
  path: string
  isGit: boolean
}

export interface DirListing {
  path: string
  parent: string | null
  entries: DirEntry[]
}

export interface GitCommit {
  hash: string
  message: string
  author: string
  /** ISO 8601 */
  date: string
}

/** A git repo. A project folder can hold more than one repo. */
export interface RepoInfo {
  /** Path relative to the project root; "." = project root or the repo that contains it */
  relPath: string
  name: string
  /** The repo's real root (absolute) */
  root: string
  branch: string | null
  remoteName: string | null
  remoteUrl: string | null
  lastCommit: GitCommit | null
  dirty: boolean
}

export interface PathInspection {
  path: string
  exists: boolean
  isDir: boolean
  writable: boolean
  isEmpty: boolean
  repos: RepoInfo[]
  existingProjectId: string | null
}

export type GitLinkSource = 'auto-detected' | 'initialized' | 'manual'

export interface ProjectGit {
  linked: boolean
  source: GitLinkSource | null
  repos: RepoInfo[]
  scannedAt: string | null
}

export type AnalysisStatus = 'idle' | 'running' | 'done' | 'failed'

export interface ActivityItem {
  at: string
  text: string
}

export interface SubProject {
  name: string
  path: string
  role: string
  stack: string[]
  description: string
  /** The subproject's document, relative to the project root (e.g. `.claude/subprojects/api.md`) */
  docPath?: string | null
}

export interface Relation {
  from: string
  to: string
  kind: string
  description: string
}

/** Slot work layout suggested by the analysis */
export interface WorkspaceSuggestion {
  runtime: SlotRuntime
  dbMode: DbMode
  dbEngine: string
  /** Missing in old analyses */
  services?: string
  env: string
  setupCommand: string
  startCommand: string
  testCommand: string
  agentCommands?: string
  notes: string
}

export interface Analysis {
  status: AnalysisStatus
  model: string | null
  effort: string | null
  startedAt: string | null
  finishedAt: string | null
  activity: ActivityItem[]
  layout: 'single' | 'multi' | null
  summary: string | null
  stack: string[]
  subprojects: SubProject[]
  relations?: Relation[]
  workspace?: WorkspaceSuggestion | null
  /** Whether the suggestion was applied to the slot settings automatically */
  workspaceApplied?: boolean
  docPath: string | null
  error: string | null
  costUsd: number | null
  durationMs: number | null
}

export interface Project {
  id: string
  name: string
  path: string
  createdAt: string
  git: ProjectGit
  analysis: Analysis
  runs: Run[]
  integrations: Integration[]
  slots: SlotSettings
  agents: StepModel[]
  /** The user saved slots by hand; the analysis suggestion is not applied automatically */
  slotsCustomized?: boolean
  pipeline: PipelineSettings
  /** Per repo, the repository link where the PR is opened */
  repoLinks?: RepoLink[]
}

/** Integration and scope where the repo's PR is opened ("owner/repo", full path on GitLab, "project/repo" on Azure) */
export interface RepoLink { repo: string; integrationId: string; scope: string }
/** ssh/credential setting the repo uses for remote operations. Executable values (sshCommand,
 *  credential helper) come in full; others may have secret parts masked (`masked`). */
export interface ConfigEntry {
  key: string
  value: string
  /** Server-keyed fingerprint; approval is requested with this list */
  fingerprint: string
  approved: boolean
  masked: boolean
  /** Cannot be approved: refers to an in-project/relative path */
  rejected?: string | null
}
export interface RemoteConfigView {
  repo: string
  name: string
  entries: ConfigEntry[]
  needsApproval: boolean
  /** An entry is masked: the full value must be shown before approval */
  masked: boolean
  /** Values are unmasked in this response */
  revealed: boolean
  error?: string | null
}

// ---------- slots and stage models ----------

export type SlotRuntime = 'docker' | 'native' | 'mixed'
export type DbMode = 'none' | 'shared' | 'per-slot'
export interface SlotDef { id: string; name: string; /** Maximum minutes a job can hold the slot; null/absent = unlimited */ maxMinutes?: number | null }
export interface Teardown {
  stopApp: boolean
  composeDown: boolean
  removeWorktree: boolean
  deleteBranch: boolean
  /** Extra cleanup command; {project} {slot} {port} {db} {path} */
  command: string
}
export interface SlotSettings {
  slots: SlotDef[]
  runtime: SlotRuntime
  worktreeRoot: string | null
  basePort: number
  portStep: number
  dbMode: DbMode
  dbEngine: string
  /** {project} {slot} */
  dbName: string
  /** KEY=value lines; {project} {slot} {port} {db} {path} */
  env: string
  setupCommand: string
  startCommand: string
  testCommand: string
  /** Extra command prefixes the development agent may run in Bash (one per line) */
  agentCommands: string
  /** Computed by the server: old records whose program can no longer be allowed (read only) */
  blockedAgentCommands?: string[]
  /** Computed by the server: records always asked because of package manager rules (read only) */
  neverAutoAgentCommands?: string[]
  /** Extra service ports: name=offset per line (port = slot port + offset; main port app) */
  services: string
  /** A slot with no agent activity for this many minutes counts as "stale" */
  idleMinutes: number
  teardown: Teardown
}

export type Step = 'project-analysis' | 'analysis' | 'planning' | 'development' | 'review' | 'task-test' | 'test' | 'deploy'
export type Effort = 'low' | 'medium' | 'high' | 'xhigh' | 'max'
export interface StepModel { step: Step; model: string; effort: Effort }
/** A model Claude Code offers; if `efforts` is empty it does not support effort */
export interface ModelOption { id: string; label: string; legacy: boolean; efforts: Effort[]; isNew: boolean }
/** `fetchedAt` null: the list could not be fetched from the CLI yet, fallback list */
export interface ModelCatalog { models: ModelOption[]; fetchedAt: string | null }

// ---------- resources ----------

export interface Usage { cpu: number; mem: number; processes: number; containers: number }
export interface TopProc { pid: number | null; name: string; cpu: number; mem: number; container: boolean }
export interface WorkspaceUsage {
  id: string
  name: string
  slot: boolean
  path: string
  exists: boolean
  port: number | null
  usage: Usage
  disk: number | null
  top: TopProc[]
}
export interface ResourcePoint { t: number; cpu: number; mem: number; sysCpu: number; sysMem: number }
export interface ResourceReport {
  sampledAt: string | null
  intervalMs: number
  system: { cpu: number; cpuCount: number; memUsed: number; memTotal: number; diskMount: string | null; diskUsed: number | null; diskTotal: number | null }
  factory: Usage
  project: Usage
  projectDisk: number | null
  workspaces: WorkspaceUsage[]
  history: ResourcePoint[]
  docker: boolean
  worktreeRoot: string
}

// ---------- integrations ----------

export type Provider = 'github' | 'gitlab' | 'bitbucket' | 'jira' | 'trello' | 'azure-devops'

export interface ExternalScope {
  id: string
  name: string
  url: string | null
}

export interface ExternalItem {
  id: string
  key: string
  title: string
  /** issue | pr | card | Jira/Azure work item type */
  kind: string
  status: string | null
  assignee: string | null
  url: string | null
  updatedAt: string | null
  scope: string
}

export interface IntegrationStatus {
  state: 'unknown' | 'ok' | 'failed'
  user: string | null
  checkedAt: string | null
  error: string | null
}

export interface Integration {
  id: string
  provider: Provider
  name: string
  url: string
  account: string | null
  scopes: ExternalScope[]
  tokenHint: string | null
  insecure: boolean
  status: IntegrationStatus
  createdAt: string
}

export interface IntegrationInput {
  provider: Provider
  name?: string
  url?: string
  account?: string
  token: string
  scopes?: ExternalScope[]
}

export interface IntegrationUpdate {
  name?: string
  url?: string
  account?: string
  token?: string
  scopes?: ExternalScope[]
}

export interface ProjectDoc {
  path: string
  content: string
}

export interface AppSettings {
  language: 'tr' | 'en'
  /** New jobs wait while a Claude usage limit is at least this full; 0 = off */
  usageHoldPercent?: number
}

/** Claude usage limits as last reported while an agent ran */
export interface Usage {
  at: string | null
  /** `five_hour`, `seven_day` …; utilization is 0–1 */
  windows: Record<string, { utilization: number; resetsAt: string | null }>
  limitedUntil: string | null
}

export interface TokenUsage {
  input: number
  output: number
  cacheRead: number
  cacheWrite: number
}

export type RunStatus = 'queued' | 'running' | 'done' | 'failed'

/** Agent process running / queued / finished in the project */
export interface Run {
  id: string
  kind: 'analysis'
  title: string
  status: RunStatus
  model: string | null
  effort: string | null
  queuedAt: string
  startedAt: string | null
  finishedAt: string | null
  durationMs: number | null
  costUsd: number | null
  usage: TokenUsage | null
  error: string | null
}

export type ClaudeFileKind = 'memory' | 'doc' | 'sub-doc' | 'command' | 'skill' | 'skill-file' | 'agent'

export interface ClaudeFile {
  /** Path relative to the project root, e.g. `.claude/commands/test.md` */
  path: string
  kind: ClaudeFileKind
  name: string
  description: string | null
  size: number
  modifiedAt: string | null
  /** Not text; cannot be edited */
  binary?: boolean
}

export interface SkillCandidate { name: string; path: string; url: string }
export type SkillImportResult =
  | { status: 'imported'; name: string; files: ClaudeFile[]; skipped: string[]; source: string }
  | { status: 'choose'; candidates: SkillCandidate[] }

export interface ClaudeFiles {
  dir: string
  files: ClaudeFile[]
}

export type BudgetLoad = 'always' | 'listing' | 'on-demand'
export type BudgetSource = 'project' | 'global' | 'auto-memory'
export interface BudgetItem { path: string; load: BudgetLoad; source: BudgetSource; bytes: number; tokens: number; lines: number; modifiedAt: string | null }
export type BudgetWarning =
  | { code: 'memory-index-long'; lines: number }
  | { code: 'large-always-file'; path: string; tokens: number }
export interface ContextBudget {
  memoryDir: string
  memoryDirExists: boolean
  items: BudgetItem[]
  totals: { always: number; listing: number; onDemand: number }
  warnings: BudgetWarning[]
}

export type LintSeverity = 'error' | 'warning' | 'info'
export type LintRule =
  | 'missing-frontmatter' | 'missing-field' | 'invalid-type' | 'dead-index-link' | 'orphan-file'
  | 'duplicate-name' | 'broken-wikilink' | 'stale-path' | 'long-index-line' | 'task-status'
  | 'relative-date' | 'large-file' | 'old-file'
export interface LintFinding { rule: LintRule; severity: LintSeverity; file: string; line: number | null; subject: string | null }
export interface MemoryGuardStatus { installed: boolean; settingsPath: string; sfPath: string | null }
export interface MemoryLintReport { memoryDir: string; exists: boolean; filesChecked: number; findings: LintFinding[] }

export type ProposalKind = 'duplicate' | 'conflict' | 'derivable' | 'task-state' | 'to-hook' | 'stale' | 'merge' | 'condense'
export type MemoryOp = { op: 'delete'; file: string } | { op: 'write'; file: string; content: string; indexLine: string | null }
export type ProposalStatus = 'pending' | 'applied' | 'rejected' | 'failed'
export interface Coverage { file: string; quote: string; found: boolean }
export interface Proposal {
  id: string
  kind: ProposalKind
  title: string
  what: string
  outcome: string
  benefit: string
  files: string[]
  ops: MemoryOp[]
  savedAlways: number
  savedOnDemand: number
  status: ProposalStatus
  error: string | null
  coveredBy?: Coverage[]
}
export type AuditState = 'running' | 'done' | 'failed'
export interface MemoryAudit {
  state: AuditState
  startedAt: string
  finishedAt: string | null
  error: string | null
  costUsd: number | null
  summary: string | null
  proposals: Proposal[]
}

export type BudgetReason =
  | { kind: 'job-start'; jobKey: string }
  | { kind: 'audit-start' }
  | { kind: 'proposal-applied'; proposalId: string }
export interface BudgetEntry { at: string; reason: BudgetReason; always: number; listing: number; onDemand: number }
export interface EvalJob {
  key: string
  title: string
  finishedAt: string
  costUsd: number
  input: number
  output: number
  cacheRead: number
  cacheWrite: number
  sessions: number
  budgetAtStart: number | null
}
export interface EvalReport { history: BudgetEntry[]; jobs: EvalJob[] }

export type CreateProjectInput =
  | { mode: 'open'; path: string; name?: string }
  | { mode: 'create'; parentPath: string; name: string; initGit: boolean }

export interface UpdateProjectInput {
  name?: string
  gitLinked?: boolean
  slots?: SlotSettings
  agents?: StepModel[]
  pipeline?: PipelineSettings
  repoLinks?: RepoLink[]
}

export class ApiError extends Error {
  code: string
  status: number
  constructor(message: string, code: string, status = 400) {
    super(message)
    this.code = code
    this.status = status
  }
}

// ---------- jobs ----------

export type Stage = 'backlog' | 'analysis' | 'planning' | 'development' | 'test' | 'chain' | 'done'
export type JobState = 'waiting' | 'running' | 'question' | 'approval' | 'blocked' | 'done' | 'failed'
export type Phase = 'dev' | 'review' | 'test'
export type JobKind = 'feature' | 'bug' | 'improvement'
export type Priority = 'low' | 'normal' | 'high'
export type TaskState = 'todo' | 'active' | 'done' | 'failed'

export interface Requirement {
  text: string
  criteria: string[]
  repos: string[]
}

export interface QuestionOption {
  label: string
  detail?: string | null
  recommended: boolean
}

export interface Question {
  id: string
  topic: string
  question: string
  why: string
  options: QuestionOption[]
  multi: boolean
  answer?: string[] | null
  /** Answered by autonomous mode with the recommended options */
  auto?: boolean
  /** Stage the question was asked in (absent in old records → analysis) */
  stage?: Stage | null
}

/** Backend `Task`; called JobTask in TS so it does not clash with the name Task */
/** Plain summary the agent leaves for the approver */
export interface TaskSummary {
  changes: string[]
  checks: string[]
  cautions: string[]
}

export interface JobTask {
  id: string
  key: string
  title: string
  plan: string
  state: TaskState
  dependsOn: string[]
  commit?: string | null
  /** Handoff note the agent left with task_done */
  note?: string | null
  summary?: TaskSummary | null
  /** Task added in a (tainted) round opened by external feedback */
  tainted?: boolean
}

export interface PermissionRequest {
  id: string
  tool: string
  command: string
  description: string
  /** Prefix added to the project with "Always allow"; absent for compound commands */
  prefix?: string | null
  createdAt: string
  /** Requested in a round opened by external feedback (no "Always") */
  tainted?: boolean
  /** The edit target is outside the slot worktree */
  outsideSlot?: boolean
}

export interface AgentSession {
  id: string
  stage: Stage
  sessionId: string | null
  status: RunStatus
  model: string | null
  effort: string | null
  startedAt: string
  finishedAt: string | null
  costUsd: number | null
  usage: TokenUsage | null
  error: string | null
  /** Context size in the last assistant message (tokens) */
  contextTokens?: number | null
  /** Task the development session worked on (absent in old records) */
  taskKey?: string | null
  /** Node of the chain Prompt node session */
  node?: string | null
  /** Replies of the main agent, and Read/Grep/Glob calls with subagents (absent in old records) */
  turns?: number
  searches?: number
  /** Wiki pages given to the session */
  wikiPages?: string[]
}

export interface JobEvent {
  at: string
  text: string
  tone: 'info' | 'ok' | 'warn' | 'error'
  /** Allowed by autonomous mode; only the latest of these are among the events */
  auto?: boolean
}

/** Command or edit that autonomous mode allowed, never cut */
export interface Approval {
  at: string
  stage: Stage
  command: string
}

export interface Job {
  id: string
  projectId: string
  key: string
  title: string
  kind: JobKind
  priority: Priority
  stage: Stage
  state: JobState
  phase: Phase | null
  /** Short status line; live progress text while a tool runs */
  note: string
  requirement: Requirement
  /** Absent in old responses, like the fields below */
  labels?: string[]
  /** Off: the request is used as the spec */
  runAnalysis?: boolean
  /** Off: the job is developed as a single task */
  runPlanning?: boolean
  /** Closed from the Backlog without an agent */
  byHand?: boolean
  spec: string | null
  questions: Question[]
  tasks: JobTask[]
  slot: string | null
  branch: string | null
  sessions: AgentSession[]
  events: JobEvent[]
  createdAt: string
  updatedAt: string
  costUsd: number | null
  /** Pending permission requests for commands not on the agent's allow list */
  permissions?: PermissionRequest[]
  /** Handoff note the agent left while asking a question (ask tool) */
  handoff?: { stage: Stage; text: string; createdAt: string } | null
  /** Independent groups of the plan (task keys); set while awaiting the split decision */
  splitProposal?: string[][] | null
  /** Source job key, if created by a split */
  splitFrom?: string | null
  /** Keys of the jobs split from this job */
  splitInto?: string[]
  /** Run history of the gate stages (Test), newest last */
  checks?: CheckRun[]
  /** Number of fix rounds from Test back to development */
  fixRounds?: number
  /** Current node in the chain (Chain stage only) */
  chainNode?: string | null
  /** PRs opened by the open-PR node (per repo) */
  prs?: PrRef[]
  /** Files the branch changed, recorded when the job finished */
  changedFiles?: { at: string } | null
  /** How many commands and edits autonomous mode allowed */
  autoApprovals?: number
  /** Linked external record */
  external?: ExternalRef | null
  /** Read status while on a Wait node */
  wait?: WaitStatus | null
  /** (Tainted) round opened by external feedback; null when the round ends */
  taint?: Taint | null
  /** Number of rounds opened by external feedback */
  feedbackRounds?: number
  /** Suspicious external comments held by the Wait screen */
  quarantine?: QuarantinedNote[]
  /** Guardrail audit awaiting approval (the job is locked while set) */
  guardrail?: GuardrailAudit | null
  /** Non-risky ignored files that changed in the last passed tainted round audit (`<repo>:<path>`) */
  ignoredChanges?: string[]
}

export interface BranchBase { repo: string; sha: string }

export interface DiffLine { kind: 'context' | 'add' | 'del'; old?: number; new?: number; text: string }
export interface DiffHunk { header: string; lines: DiffLine[] }
export interface DiffFile {
  path: string
  oldPath: string | null
  status: 'modified' | 'added' | 'deleted' | 'renamed'
  added: number
  removed: number
  binary: boolean
  /** Too long: some or all lines are left out */
  truncated: boolean
  hunks: DiffHunk[]
}
export interface JobDiff {
  /** From the slot's working folder (otherwise from the branch) */
  live: boolean
  repos: { repo: string; files: DiffFile[]; error: string | null }[]
}
/** Note on lines of the diff; `old`: line numbers of the old version */
export interface ReviewNote { repo: string; path: string; old: boolean; start: number; end: number; excerpt: string; text: string }

export type Trust = 'trusted' | 'untrusted' | 'unknown'
export type ScreenLabel = 'unscreened' | 'ok' | 'flagged' | 'forwarded' | 'screenfailed'

/** A single external feedback note of a Wait check */
export interface FeedbackNote {
  id: string
  author: string
  authorId?: string | null
  trust: Trust
  text: string
  at?: string | null
  label?: ScreenLabel
  reason?: string | null
}

export type QuarantineState = 'pending' | 'forwarded' | 'dismissed'

export interface QuarantinedNote {
  /** Key computed by the server (identity + text digest); sent back when deciding */
  key: string
  note: FeedbackNote
  reason: string
  node: string
  fingerprint: string
  state: QuarantineState
  delivered: boolean
  at: string
}

export interface Taint {
  since: string
  waitNode: string
  bases?: BranchBase[]
  /** File snapshot from the round start; without it a revert cannot be verified */
  snapshot?: { entries: Record<string, string> } | null
  reestablished?: boolean
  sessionStarted?: boolean
}

export type AuditVerdict = 'aligned' | 'outOfScope' | 'harmful' | 'failed' | 'risky'

export interface GuardrailAudit {
  id: string
  at: string
  node: string
  verdict: AuditVerdict
  /** Sonnet's reasons (English, as is) */
  reasons: string[]
  protectedChanges: string[]
  outsideGit: string[]
  snapshotError: boolean
  diffStat: string
  bases?: BranchBase[]
  heads?: BranchBase[]
  /** Unverified, regenerated folders */
  unverifiedDirs?: string[]
  /** New or changed ignored files that do not block (not risky): info */
  ignoredChanges?: string[]
  /** Revert was tried but could not be completed; the "finish anyway" path depends on this */
  revertAttempted?: boolean
  /** Trimmed diff the audit saw (plain text) */
  diff?: string
  /** The diff was trimmed, or some files never made it in */
  diffTruncated?: boolean
}

/** Result of one run of the Test stage */
export interface CheckRun {
  id: string
  stage: Stage
  /** Fix round at the time of the run (first test 0) */
  round: number
  passed: boolean
  report: string
  failures: string[]
  /** What the test could not try (absent: nothing) */
  untested?: { what: string; why: string }[]
  at: string
  /** Id of the chain node (Chain only) */
  node?: string | null
  /** Node name at the time of the run */
  nodeName?: string | null
  /** External feedback notes read by the Wait check */
  feedback?: FeedbackNote[]
}

/** Exit target of a chain node */
export type Target = { kind: 'next' } | { kind: 'node'; id: string } | { kind: 'development' } | { kind: 'done' } | { kind: 'stop' }

export type NodeKind =
  | { type: 'prompt'; prompt: string; model?: string | null; effort?: string | null; allowedCommands: string[] }
  | { type: 'script'; command: string; timeoutMinutes: number }
  | { type: 'merge'; targetBranch: string; push: boolean }
  | { type: 'openPr'; targetBranch: string; draft: boolean }
  | { type: 'wait'; source: WaitSource; rules: WaitRule[]; timeoutHours?: number | null }
  | { type: 'unsupported' }

/** Source the Wait node reads */
export type WaitSource = 'prState' | 'externalIssueStatus'
/** Wait rule: read value → target */
export interface WaitRule { value: string; target: Target }
/** Values of the PR state source (server `PR_STATES`) */
export const PR_STATES = ['open', 'approved', 'changes_requested', 'merged', 'closed'] as const

/** PR opened/found by the open-PR node (per repo) */
export interface PrRef {
  repo: string
  integrationId: string
  provider: Provider
  scope: string
  number: number
  url: string
  targetBranch: string
  headSha: string
  pushedAt: string
}

/** External record the job is linked to (Jira, issue, work item, card) */
export interface ExternalRef {
  integrationId: string
  provider: Provider
  scope: string
  itemId: string
  key: string
  title: string
  url?: string | null
}

/** Read status of a job on a Wait node */
export interface WaitStatus {
  node: string
  round: number
  since: string
  checkedAt?: string | null
  value?: string | null
  fingerprint?: string | null
  error?: string | null
  errors: number
  consumed?: { value: string; fingerprint: string } | null
}

/** One node of the user-defined chain */
export interface ChainNode {
  id: string
  name: string
  kind: NodeKind
  onPass: Target
  onFail: Target
}

export type Transition = 'auto' | 'manual'

/** Version and self update of Software Factory */
export interface UpdateStatus {
  current: string
  /** Installed from a release package; a source checkout is updated with git */
  packaged: boolean
  /** null: not checked yet, or nothing has been released */
  latest: string | null
  page: string | null
  available: boolean
  phase: 'idle' | 'downloading' | 'installing' | 'restarting'
  /** 0–100 while downloading */
  percent: number
  error: string | null
}

/** Local models of memory search (semantic search + reranking) */
export interface MemoryModelsStatus {
  /** Whether there is a prebuilt package for this operating system/processor */
  supported: boolean
  installed: boolean
  installing: boolean
  /** 0–100 while installing */
  percent: number
  sizeMb: number
  error: string | null
}

/** Headless browser install of the Test stage */
export interface BrowserStatus {
  npx: boolean
  installed: boolean
  installing: boolean
  /** Error of the last failed install */
  error: string | null
}

/** Agent guardrails (external feedback safety) */
export interface GuardrailSettings {
  screenInput: boolean
  containTainted: boolean
  /** 1–20 */
  maxFeedbackRounds: number
  /** 1–20 */
  maxNotesPerAuthor: number
  /** Protected path patterns added to the built-in list (≤20) */
  extraProtected: string[]
}

export interface PipelineSettings {
  /** Answers permission requests and questions after Planning by itself; changed only through `api.setAutonomous` */
  autonomous?: boolean
  /** Defaults of the same choices on a new job */
  runAnalysis?: boolean
  runPlanning?: boolean
  analysisToPlanning: Transition
  planningToDevelopment: Transition
  /** Development → Test (when the Test stage is on) */
  developmentToTest: Transition
  /** Entry into Done: Test → Done; Development → Done when Test is off */
  testToDone: Transition
  /** Automatic return to development when Test fails */
  testFailureToDevelopment: Transition
  /** Limit of automatic fix rounds (1–10) */
  testFixRounds: number
  /** API and UI test stage */
  testStageEnabled: boolean
  questionWaitMinutes: number
  keyPrefix: string
  /** Code review stage within development */
  reviewEnabled: boolean
  /** Task test within development (sf-tester subagent) */
  testEnabled: boolean
  /** If the session context exceeds this, a fresh session with a handoff note after answers (0 = off) */
  handoffContextTokens: number
  /** Chain after development (and Test); empty = no chain */
  chain: ChainNode[]
  /** Forward external comments with unverified authors to Wait's fix task (inside a data block) */
  forwardUnverifiedFeedback: boolean
  /** Jobs interrupted by a server restart continue by themselves */
  resumeAfterRestart?: boolean
  /** Agent guardrails (may be absent in old projects → default) */
  guardrails?: GuardrailSettings
  /** Computed by the server: commands of Prompt nodes with restricted permission (read only) */
  askNodeCommands?: string[]
  /** Project job memory (may be absent in old projects → default) */
  memory?: MemorySettings
  /** Automatic refresh of the project documents (may be absent in old responses → off) */
  docRefresh?: { enabled: boolean; jobs: number }
}

/** Finished job whose work was not found in the branch the project folder has checked out */
export interface Unmerged {
  jobId: string
  branch: string
  into: string
  /** Other finished, unmerged jobs that changed the same files */
  overlaps: { jobId: string; key: string; count: number; files: string[] }[]
}

/** Jobs finished since the project documents were written */
export interface DocRefreshStatus {
  jobs: number
  /** Finished, but not merged into the project folder */
  notMerged: number
  offer: boolean
}

// ---------- project job memory ----------

export interface MemorySettings {
  enabled: boolean
  /** When distilling runs: always when there are no jobs, or only outside working hours */
  window: 'always' | 'offHours'
  /** Project wiki (absent in old responses: on) */
  wiki?: boolean
}

/** One area of the project, written by the distiller after a job */
export interface WikiPage {
  id: number
  slug: string
  title: string
  summary: string
  flow: string
  files: { repo: string; path: string; role: string }[]
  rules: { text: string; source: string }[]
  affects: string
  jobKey: string
  createdAt: string
  updatedAt: string
  canUndo: boolean
  /** Its files changed too much: not given to agents */
  stale: boolean
}

export type NoteKind = 'pitfall' | 'decision' | 'summary' | 'reuse' | 'review_finding' | 'test_finding'
export type NoteStatus = 'active' | 'retired' | 'superseded' | 'suspect'
export type NoteOrigin = 'auto' | 'manual' | 'seed'

export interface NoteFile { repo: string; path: string }

export interface MemoryNote {
  id: number
  /** "M-12" */
  label: string
  kind: NoteKind
  /** English text the agents read */
  text: string
  tags: string[]
  files: NoteFile[]
  jobId: string | null
  jobKey: string | null
  origin: NoteOrigin
  status: NoteStatus
  supersededBy: number | null
  createdAt: string
  updatedAt: string
  usefulCount: number
  irrelevantCount: number
  shownCount: number
  /** Distilled from a round opened by external feedback */
  sourceTainted?: boolean
  /** Source of a note extracted from the project */
  sourceRef?: string | null
}

export interface ScorePart {
  source: 'file' | 'dir' | 'keyword' | 'semantic' | 'kind' | 'age' | 'irrelevant' | 'tainted'
  value: number
}

export interface ScoredNote {
  note: MemoryNote
  score: number
  parts: ScorePart[]
  warning: string | null
  fromArchive: boolean
}

export interface NoteInput {
  kind: NoteKind
  text: string
  tags?: string[]
  files?: NoteFile[]
  jobId?: string
}
export type NotePatch = Partial<Pick<NoteInput, 'kind' | 'text' | 'tags' | 'files'>>

export type QueueState = 'queued' | 'running' | 'done' | 'failed' | 'skipped'
export type WaitReason = 'agents' | 'window' | 'limit' | 'disabled'
/** Error/skip type of a distill record (the client translates the text) */
export type QueueErrorKind = 'storage' | 'agent' | 'audit' | 'crashed' | 'project_gone' | 'memory_off' | 'job_gone' | 'not_done' | 'source'

export interface MemoryQueueItem {
  jobId: string
  jobKey: string
  state: QueueState
  source: 'done' | 'backfill'
  attempts: number
  /** Raw detail (English) */
  lastError: string | null
  /** Absent in old records */
  errorKind?: QueueErrorKind | null
  waitReason: WaitReason | null
  jobDoneAt: string
  queuedAt: string
  startedAt: string | null
  finishedAt: string | null
  costUsd: number | null
  /** Job title in the queue list (null if the job is deleted) */
  title?: string | null
}

export interface MemoryQueue {
  items: MemoryQueueItem[]
  backfill: { on: boolean; remaining: number }
  distilling: boolean
}

export interface MemoryTerm {
  id: number
  term: string
  english: string
  note: string
  origin: NoteOrigin
}
export interface TermInput { term: string; english: string; note?: string }

export interface MemoryProposal { note: MemoryNote; at: string }
export interface MemoryProposals { open: MemoryProposal[]; accepted: MemoryProposal[] }
export type ProposalAction = 'accept' | 'keep' | 'dismiss'

/** Run that seeds memory from the existing project */
export interface SeedRun {
  id: number
  docs: boolean
  git: boolean
  limit: number
  state: 'running' | 'paused' | 'done'
  createdAt: string
  finishedAt: string | null
  total: number
  done: number
  failed: number
}
export interface SeedPackage {
  id: number
  runId: number
  state: QueueState
  attempts: number
  lastError: string | null
  errorKind: QueueErrorKind | null
  waitReason: WaitReason | null
  costUsd: number | null
}
export interface SeedEstimate { docs: number; docPackages: number; git: number; gitPackages: number; gitError: string | null }
export interface SeedView {
  enabled: boolean
  dismissed: boolean
  usesPrs: boolean
  pending: number
  run: SeedRun | null
  packages: SeedPackage[]
  estimate?: SeedEstimate
}
export interface SeedProposal {
  id: number
  /** "P-3" */
  label: string
  runId: number
  kind: NoteKind
  text: string
  tags: string[]
  files: NoteFile[]
  sourceRef: string
  sourceTainted: boolean
  replaces: number | null
  edited: boolean
  createdAt: string
}

export interface MemoryHealth {
  counts: Record<NoteStatus, number>
  withdrawn: MemoryNote[]
  metrics: { total: number; shown30: number; useful30: number; irrelevant30: number; usefulRate: number | null }
}

export interface NoteUse {
  note: MemoryNote
  stage: string
  query: string
  at: string
  verdict: 'useful' | 'irrelevant' | null
  fromArchive: boolean
}

export interface JobMemory {
  notes: MemoryNote[]
  used: NoteUse[]
  queue: MemoryQueueItem | null
}

export interface MemorySearchParams { q?: string; files?: string[]; kinds?: NoteKind[]; status?: NoteStatus[] }
export interface MemoryNotesParams { status?: NoteStatus[]; kind?: NoteKind[]; job?: string; limit?: number }

export type LeaseStatus = 'preparing' | 'ready' | 'busy' | 'stale' | 'releasing'

export interface SlotLease {
  slotId: string
  jobId: string
  jobKey: string
  acquiredAt: string
  lastActivityAt: string
  status: LeaseStatus
  agentPid?: number | null
  /** In parallel mode, the task the lease belongs to (e.g. SF-12-2) */
  taskKey?: string | null
  /** Slot held because cleanup was refused (reason); releasing it forces the cleanup */
  held?: string | null
}

export interface AppInfo {
  pid: number
  startedAt: string
  port: number
  url: string
}

export interface SlotView {
  id: string
  name: string
  maxMinutes: number | null
  lease: SlotLease | null
  app: AppInfo | null
}

export type TranscriptItem =
  /** system: Factory's automatic message to the agent (assignment, answer list, nudge) */
  | { kind: 'user'; text: string; at: string; system?: boolean }
  | { kind: 'assistant'; text: string; at: string }
  /** preview: short diff with `-`/`+` lines for Edit/Write */
  | { kind: 'tool'; tool: string; target: string; status: 'ok' | 'error'; output?: string; preview?: string }
  | { kind: 'subagent'; name: string; task: string; status: 'running' | 'done' }

export interface CreateJobInput {
  title: string
  kind?: JobKind
  priority?: Priority
  requirement: Requirement
  labels?: string[]
  runAnalysis?: boolean
  runPlanning?: boolean
  /** Put it in the Backlog instead of starting it */
  backlog?: boolean
}

export interface UpdateJobInput {
  title?: string
  kind?: JobKind
  priority?: Priority
  requirement?: Requirement
  labels?: string[]
  runAnalysis?: boolean
  runPlanning?: boolean
}
