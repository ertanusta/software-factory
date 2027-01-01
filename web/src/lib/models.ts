// Selectable Claude models: the list comes from the server (from the Claude Code CLI), not kept by hand.
import { reactive } from 'vue'
import { toast } from 'vue-sonner'
import { api, type Effort, type ModelCatalog, type ModelOption } from '@/api'
import { t } from '@/i18n'

export const EFFORTS: Effort[] = ['low', 'medium', 'high', 'xhigh', 'max']

export const modelCatalog = reactive<ModelCatalog>({ models: [], fetchedAt: null })

const NOTIFIED_KEY = 'sf.notifiedModels'

/** New models are announced once per browser */
function notifyNew(models: ModelOption[]) {
  let known: string[] = []
  try { known = JSON.parse(localStorage.getItem(NOTIFIED_KEY) ?? '[]') } catch { /* corrupt record: start over */ }
  if (!Array.isArray(known)) known = []
  const fresh = models.filter(m => m.isNew && !known.includes(m.id))
  if (!fresh.length) return
  try { localStorage.setItem(NOTIFIED_KEY, JSON.stringify([...known, ...fresh.map(m => m.id)])) } catch { /* storage disabled */ }
  toast.info(t('models.newModel', { names: fresh.map(m => m.label).join(', ') }), { description: t('models.newModelHint') })
}

export function setCatalog(c: ModelCatalog) {
  modelCatalog.models = c.models
  modelCatalog.fetchedAt = c.fetchedAt
  notifyNew(c.models)
}

/** Takes the list we have; if stale the server refreshes in the background and sends the result as a `models` event */
export async function loadModels() {
  setCatalog(await api.models())
}

export const findModel = (id: string) => modelCatalog.models.find(m => m.id === id)

/** Efforts the model supports; all of them if the model isn't listed, since it's unknown */
export const effortsFor = (id: string): Effort[] => findModel(id)?.efforts ?? EFFORTS

/** Lowers an unsupported effort to the nearest supported level below it (else the lowest) */
export function clampEffort(id: string, effort: Effort): Effort {
  const ok = effortsFor(id)
  if (!ok.length || ok.includes(effort)) return effort
  return [...ok].reverse().find(e => EFFORTS.indexOf(e) < EFFORTS.indexOf(effort)) ?? ok[0]
}

/** Relative cost tier (only to show direction), from the model family */
export function modelTier(id: string): number {
  if (/haiku/i.test(id)) return 1
  if (/opus|fable/i.test(id)) return 3
  return 2
}
