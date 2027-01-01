<script setup lang="ts">
// Per-repo repository link in the Git card: the integration and scope the Open PR node opens the PR with.
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { LoaderCircle } from 'lucide-vue-next'
import { api, type Project, type RepoLink } from '@/api'
import { t } from '@/i18n'
import { upsertProject } from '@/stores/app'
import { integrationLabel, isCodeIntegration, suggestRepoLink } from '@/lib/providers'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'

const props = defineProps<{ project: Project }>()

interface Row { repo: string; name: string; integrationId: string; scope: string }
const rows = ref<Row[]>([])
const saving = ref(false)

function reset() {
  rows.value = props.project.git.repos.map((r) => {
    const l = props.project.repoLinks?.find(x => x.repo === r.relPath)
    return { repo: r.relPath, name: r.name, integrationId: l?.integrationId ?? '', scope: l?.scope ?? '' }
  })
}
watch(() => [props.project.git.repos, props.project.repoLinks], reset, { immediate: true, deep: true })

const codeIntegrations = computed(() => props.project.integrations.filter(isCodeIntegration))
const suggestion = (row: Row): RepoLink | null => {
  const repo = props.project.git.repos.find(r => r.relPath === row.repo)
  const s = repo ? suggestRepoLink(repo, props.project.integrations) : null
  return s && (s.integrationId !== row.integrationId || s.scope !== row.scope) ? s : null
}
function applySuggestion(row: Row, s: RepoLink) {
  row.integrationId = s.integrationId
  row.scope = s.scope
}

const links = computed<RepoLink[]>(() => rows.value.filter(r => r.integrationId).map(r => ({ repo: r.repo, integrationId: r.integrationId, scope: r.scope.trim() })))
const dirty = computed(() => JSON.stringify(links.value) !== JSON.stringify((props.project.repoLinks ?? []).map(l => ({ repo: l.repo, integrationId: l.integrationId, scope: l.scope }))))

async function save() {
  saving.value = true
  try {
    upsertProject(await api.updateProject(props.project.id, { repoLinks: links.value }))
    toast.success(t('git.repoLinksSaved'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <div v-if="rows.length" class="space-y-1">
    <div class="flex items-center gap-2">
      <div class="min-w-0 flex-1">
        <p class="text-xs font-medium">{{ t('git.repoLinks') }}</p>
        <p class="text-[11px] text-muted-foreground">{{ t('git.repoLinksHint') }}</p>
      </div>
      <Button size="sm" class="h-7 shrink-0 px-2 text-xs" :disabled="!dirty || saving" @click="save">
        <LoaderCircle v-if="saving" class="size-3.5 animate-spin" /> {{ t('common.save') }}
      </Button>
    </div>
    <ul class="divide-y rounded-lg border">
      <li v-for="row in rows" :key="row.repo" class="flex flex-wrap items-center gap-1.5 px-3 py-1.5">
        <span class="w-28 min-w-0 truncate text-xs font-medium" :title="row.repo">{{ row.name }}</span>
        <select v-model="row.integrationId" class="h-7 min-w-0 flex-1 rounded-md border bg-transparent px-2 text-xs shadow-xs" :aria-label="t('git.repoLinks')">
          <option value="">{{ t('git.repoLinkNone') }}</option>
          <option v-for="i in codeIntegrations" :key="i.id" :value="i.id">{{ integrationLabel(i) }}</option>
        </select>
        <Input v-model="row.scope" :disabled="!row.integrationId" class="h-7 min-w-0 flex-1 font-mono text-xs max-sm:basis-full" :placeholder="t('git.repoLinkScope')" />
        <button
          v-if="suggestion(row)" type="button" class="text-[11px] text-primary hover:underline"
          @click="applySuggestion(row, suggestion(row)!)"
        >{{ t('git.repoLinkSuggest', { s: suggestion(row)!.scope }) }}</button>
      </li>
    </ul>
    <p v-if="!codeIntegrations.length" class="text-[11px] text-muted-foreground">{{ t('git.repoLinksNoIntegration') }}</p>
  </div>
</template>
