import { reactive } from 'vue'
import { api, type AppSettings, type HomeInfo, type Project, type Usage } from '@/api'
import { setLocale } from '@/i18n'
import { loadModels, setCatalog } from '@/lib/models'
import { jobsState, openProject, pushTranscript, upsertJob } from '@/stores/jobs'
import { syncAttention, trackJob } from '@/stores/notify'

/** Small, dependency-free global state. Can move to Pinia as it grows. */
export const appState = reactive({
  home: null as HomeInfo | null,
  projects: [] as Project[],
  settings: null as AppSettings | null,
  usage: null as Usage | null,
  loaded: false,
  offline: false,
})

let unsubscribe: (() => void) | null = null

async function refreshProjects() {
  appState.projects = await api.listProjects()
}

async function loadUsage() {
  try { appState.usage = await api.usage() } catch { /* shown after the next report */ }
}

export async function loadApp(force = false) {
  if (appState.loaded && !force) return
  try {
    const [home, projects, settings] = await Promise.all([api.home(), api.listProjects(), api.settings()])
    appState.home = home
    appState.settings = settings
    setLocale(settings.language)
    appState.projects = projects
    appState.offline = false
    loadModels().catch(() => {})
    loadUsage()
    syncAttention()
  } catch {
    appState.offline = true
  }
  appState.loaded = true
  // So server-side changes like analysis progress arrive live
  unsubscribe ??= api.subscribe(upsertProject, () => {
    refreshProjects().catch(() => {}).then(syncAttention)
    loadModels().catch(() => {})
    loadUsage()
    // The open project's state is fully refreshed, for job/slot changes missed while disconnected
    if (jobsState.projectId) openProject(jobsState.projectId).catch(() => {})
  }, (j) => { upsertJob(j); trackJob(j) }, pushTranscript, setCatalog, (u) => { appState.usage = u })
}

export function upsertProject(p: Project) {
  const i = appState.projects.findIndex(x => x.id === p.id)
  if (i === -1) appState.projects.push(p)
  else appState.projects[i] = p
}

export async function updateSettings(input: Partial<AppSettings>) {
  const s = await api.updateSettings(input)
  appState.settings = s
  setLocale(s.language)
  // So server messages (e.g. analysis steps) arrive in the new language
  return s
}
