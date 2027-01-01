<script setup lang="ts">
// Project integrations: code hosting (GitHub/GitLab/Bitbucket) and issue tracking (Jira/Trello/Azure DevOps).
import { computed, ref } from 'vue'
import { toast } from 'vue-sonner'
import {
  ChevronDown, ChevronRight, ExternalLink, FolderGit2, KanbanSquare, LoaderCircle, MoreHorizontal, Pencil, Plus,
  RefreshCw, Trash2, TriangleAlert,
} from 'lucide-vue-next'
import { api, type ExternalItem, type Integration, type Project } from '@/api'
import { t } from '@/i18n'
import { upsertProject } from '@/stores/app'
import { relativeTime } from '@/lib/format'
import { hostOf, providerMeta, suggestFromRemotes, type DialogPreset, type ProviderCategory } from '@/lib/providers'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'
import IntegrationDialog from './IntegrationDialog.vue'
import ProviderMark from './ProviderMark.vue'

const props = defineProps<{ project: Project }>()

const groups = computed(() => (['code', 'tracker'] as const).map(c => ({
  category: c,
  list: props.project.integrations.filter(i => providerMeta(i.provider).category === c),
})))

// Services seen in remotes but not yet connected
const suggestions = computed(() => {
  const linked = props.project.integrations.filter(i => providerMeta(i.provider).category === 'code')
  const seen = new Set<string>()
  return suggestFromRemotes(props.project.git.repos).filter((s) => {
    const k = `${s.provider}@${s.host}`
    if (seen.has(k) || linked.some(i => i.provider === s.provider && hostOf(i.url) === s.host)) return false
    seen.add(k)
    return true
  }).map(s => ({
    ...s,
    paths: suggestFromRemotes(props.project.git.repos).filter(x => x.provider === s.provider && x.host === s.host).map(x => x.path),
  }))
})

// ---------- modal ----------
const dialogOpen = ref(false)
const preset = ref<DialogPreset | null>(null)
function openDialog(p: DialogPreset) {
  preset.value = p
  dialogOpen.value = true
}
function scopesPreselect(i: Integration) {
  return suggestFromRemotes(props.project.git.repos).filter(s => s.provider === i.provider && s.host === hostOf(i.url)).map(s => s.path)
}

// ---------- operations ----------
const busy = ref<string | null>(null)
async function check(i: Integration) {
  busy.value = i.id
  try {
    const p = await api.checkIntegration(props.project.id, i.id)
    upsertProject(p)
    const now = p.integrations.find(x => x.id === i.id)
    if (now?.status.state === 'ok') toast.success(t('integrations.checkOk', { user: now.status.user ?? '' }))
    else toast.error(now?.status.error ?? t('integrations.checkFailed'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}

const removing = ref<Integration | null>(null)
const removeOpen = computed({ get: () => !!removing.value, set: (v) => { if (!v) removing.value = null } })
async function confirmRemove() {
  const i = removing.value
  if (!i) return
  busy.value = i.id
  try {
    upsertProject(await api.deleteIntegration(props.project.id, i.id))
    toast.success(t('integrations.removed', { name: i.name }))
    removing.value = null
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = null
  }
}

// ---------- open issues preview ----------
const expanded = ref<string | null>(null)
const items = ref<Record<string, ExternalItem[]>>({})
const itemsError = ref<Record<string, string>>({})
const itemsLoading = ref<string | null>(null)
async function toggleItems(i: Integration) {
  if (expanded.value === i.id) { expanded.value = null; return }
  expanded.value = i.id
  if (items.value[i.id]) return
  await loadItems(i)
}
async function loadItems(i: Integration) {
  itemsLoading.value = i.id
  delete itemsError.value[i.id]
  try {
    items.value[i.id] = await api.integrationItems(props.project.id, i.id)
  } catch (e) {
    itemsError.value[i.id] = (e as Error).message
  } finally {
    itemsLoading.value = null
  }
}

const kindClass = (k: string) => (k === 'pr' ? 'bg-primary/10 text-primary' : /bug|hata/i.test(k) ? 'bg-destructive/10 text-destructive' : 'bg-muted text-muted-foreground')
const groupIcon: Record<ProviderCategory, typeof FolderGit2> = { code: FolderGit2, tracker: KanbanSquare }
</script>

<template>
  <Card id="integrations" class="scroll-mt-24 gap-0 overflow-hidden rounded-2xl py-0 shadow-xs">
    <div class="flex items-start gap-3 border-b px-4 py-3 sm:px-5">
      <div class="min-w-0 flex-1">
        <h2 class="text-sm font-semibold">{{ t('integrations.title') }}</h2>
        <p class="text-xs text-muted-foreground">{{ t('integrations.subtitle') }}</p>
      </div>
      <Button size="sm" class="h-8 shrink-0" @click="openDialog({})"><Plus /> {{ t('integrations.add') }}</Button>
    </div>

    <!-- Remote suggestions -->
    <div v-if="suggestions.length" class="space-y-1 border-b bg-brand-soft/40 px-4 py-2 sm:px-5">
      <div v-for="s in suggestions" :key="s.provider + s.host" class="flex flex-wrap items-center gap-2 text-xs">
        <ProviderMark :provider="s.provider" size="sm" />
        <span class="min-w-0 flex-1">
          <i18n-t keypath="integrations.suggest" scope="global">
            <template #host><span class="font-mono">{{ s.host }}</span></template>
            <template #n>{{ s.paths.length }}</template>
          </i18n-t>
        </span>
        <Button variant="outline" size="sm" class="h-7 px-2 text-xs" @click="openDialog({ provider: s.provider, url: s.url, preselect: s.paths })">
          {{ t('integrations.connectProvider', { provider: providerMeta(s.provider).label }) }}
        </Button>
      </div>
    </div>

    <section v-for="g in groups" :key="g.category" class="border-b last:border-b-0">
      <div class="flex items-center gap-1.5 px-4 pt-2.5 pb-1.5 sm:px-5">
        <component :is="groupIcon[g.category]" class="size-3.5 text-muted-foreground" />
        <h3 class="text-[11px] font-medium text-muted-foreground">{{ t(`integrations.categories.${g.category}`) }}</h3>
        <button type="button" class="ml-auto flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground" @click="openDialog({ category: g.category })">
          <Plus class="size-3" /> {{ t('common.add') }}
        </button>
      </div>

      <p v-if="!g.list.length" class="px-4 pb-3 text-xs text-muted-foreground sm:px-5">{{ t(`integrations.empty.${g.category}`) }}</p>

      <ul v-else class="divide-y border-t">
        <li v-for="i in g.list" :key="i.id">
          <div class="flex items-center gap-2.5 px-4 py-2 sm:px-5">
            <ProviderMark :provider="i.provider" />
            <div class="min-w-0 flex-1">
              <p class="flex min-w-0 items-center gap-1.5 text-[13px]">
                <span class="truncate font-medium">{{ i.name }}</span>
                <span
                  class="flex shrink-0 items-center gap-1 rounded px-1 text-[10px]"
                  :class="i.status.state === 'ok' ? 'bg-success/10 text-success' : i.status.state === 'failed' ? 'bg-destructive/10 text-destructive' : 'bg-muted text-muted-foreground'"
                >
                  <span class="size-1.5 rounded-full" :class="i.status.state === 'ok' ? 'bg-success' : i.status.state === 'failed' ? 'bg-destructive' : 'bg-muted-foreground'" />
                  {{ t(`integrations.state.${i.status.state}`) }}
                </span>
                <TriangleAlert v-if="i.insecure" class="size-3 shrink-0 text-warning" :aria-label="t('integrations.insecure')" />
              </p>
              <p class="truncate text-[11px] text-muted-foreground">
                <span class="font-mono">{{ hostOf(i.url) }}</span>
                <template v-if="i.status.user"> · {{ i.status.user }}</template>
                <template v-if="i.tokenHint"> · <span class="font-mono">{{ i.tokenHint }}</span></template>
                <template v-if="i.status.checkedAt"> · {{ relativeTime(i.status.checkedAt) }}</template>
              </p>
            </div>
            <LoaderCircle v-if="busy === i.id" class="size-3.5 animate-spin text-muted-foreground" />
            <DropdownMenu>
              <DropdownMenuTrigger as-child>
                <Button variant="ghost" size="icon-sm" class="size-7" :aria-label="t('common.openMenu')"><MoreHorizontal /></Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" class="w-48">
                <DropdownMenuItem class="text-xs" @select="check(i)"><RefreshCw class="size-3.5" /> {{ t('integrations.check') }}</DropdownMenuItem>
                <DropdownMenuItem class="text-xs" @select="openDialog({ edit: i, scopesOnly: true, preselect: scopesPreselect(i) })">
                  <component :is="groupIcon[g.category]" class="size-3.5" /> {{ t(`integrations.editScopes.${g.category}`) }}
                </DropdownMenuItem>
                <DropdownMenuItem class="text-xs" @select="openDialog({ edit: i })"><Pencil class="size-3.5" /> {{ t('integrations.edit') }}</DropdownMenuItem>
                <DropdownMenuItem as="a" :href="i.url" target="_blank" rel="noopener noreferrer" class="text-xs"><ExternalLink class="size-3.5" /> {{ t('integrations.open') }}</DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem class="text-xs text-destructive focus:text-destructive" @select="removing = i"><Trash2 class="size-3.5" /> {{ t('common.delete') }}</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </div>

          <p v-if="i.status.state === 'failed' && i.status.error" class="mx-4 mb-2 rounded-md bg-destructive/5 px-2 py-1 text-[11px] text-destructive sm:mx-5">{{ i.status.error }}</p>

          <!-- Scopes + open issues -->
          <div class="flex flex-wrap items-center gap-1 px-4 pb-2 pl-[3.25rem] sm:px-5 sm:pl-[3.5rem]">
            <template v-if="i.scopes.length">
              <span v-for="s in i.scopes.slice(0, 4)" :key="s.id" class="max-w-48 truncate rounded bg-muted px-1.5 py-0.5 font-mono text-[10px]">{{ s.name }}</span>
              <span v-if="i.scopes.length > 4" class="text-[10px] text-muted-foreground">+{{ i.scopes.length - 4 }}</span>
              <button type="button" class="ml-auto flex items-center gap-0.5 rounded px-1.5 py-0.5 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground" @click="toggleItems(i)">
                <component :is="expanded === i.id ? ChevronDown : ChevronRight" class="size-3" /> {{ t(`integrations.items.${g.category}`) }}
              </button>
            </template>
            <button
              v-else type="button" class="rounded border border-dashed px-1.5 py-0.5 text-[11px] text-muted-foreground hover:border-primary/50 hover:text-primary"
              @click="openDialog({ edit: i, scopesOnly: true, preselect: scopesPreselect(i) })"
            >
              {{ t(`integrations.pickScopes.${g.category}`) }}
            </button>
          </div>

          <div v-if="expanded === i.id" class="mx-4 mb-2.5 overflow-hidden rounded-lg border sm:mx-5">
            <div v-if="itemsLoading === i.id" class="flex items-center gap-2 px-2.5 py-2 text-xs text-muted-foreground"><LoaderCircle class="size-3.5 animate-spin" /> {{ t('integrations.itemsLoading') }}</div>
            <p v-else-if="itemsError[i.id]" class="px-2.5 py-2 text-xs text-destructive">{{ itemsError[i.id] }}</p>
            <p v-else-if="!items[i.id]?.length" class="px-2.5 py-2 text-xs text-muted-foreground">{{ t('integrations.noItems') }}</p>
            <ul v-else class="max-h-72 divide-y overflow-y-auto">
              <li v-for="it in items[i.id]" :key="it.scope + it.id">
                <a :href="it.url ?? undefined" target="_blank" rel="noopener noreferrer" class="flex min-w-0 items-center gap-2 px-2.5 py-1.5 text-xs hover:bg-accent/50">
                  <span class="shrink-0 font-mono text-muted-foreground">{{ it.key }}</span>
                  <span class="shrink-0 rounded px-1 text-[10px]" :class="kindClass(it.kind)">{{ it.kind === 'pr' ? 'PR' : it.kind }}</span>
                  <span class="min-w-0 flex-1 truncate">{{ it.title }}</span>
                  <span v-if="it.status" class="hidden shrink-0 text-[11px] text-muted-foreground sm:inline">{{ it.status }}</span>
                  <span v-if="it.assignee" class="hidden max-w-28 shrink-0 truncate text-[11px] text-muted-foreground md:inline">{{ it.assignee }}</span>
                </a>
              </li>
            </ul>
            <div class="flex items-center border-t bg-muted/30 px-2.5 py-1 text-[11px] text-muted-foreground">
              <span>{{ t('integrations.itemsNote') }}</span>
              <button type="button" class="ml-auto flex items-center gap-1 hover:text-foreground" :disabled="itemsLoading === i.id" @click="loadItems(i)"><RefreshCw class="size-3" /> {{ t('integrations.refresh') }}</button>
            </div>
          </div>
        </li>
      </ul>
    </section>
  </Card>

  <IntegrationDialog v-model:open="dialogOpen" :project="project" :preset="preset" />

  <ResponsiveDialog v-model:open="removeOpen" :title="t('integrations.removeTitle', { name: removing?.name ?? '' })" :description="t('integrations.removeDesc')">
    <div class="flex flex-col-reverse gap-2 px-5 pb-6 sm:flex-row sm:justify-end sm:px-6">
      <Button variant="ghost" @click="removing = null">{{ t('common.cancel') }}</Button>
      <Button variant="destructive" :disabled="busy === removing?.id" @click="confirmRemove">{{ t('common.delete') }}</Button>
    </div>
  </ResponsiveDialog>
</template>
