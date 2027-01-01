<script setup lang="ts">
// Links the job to an external record (Jira, Trello card, Azure work item, GitHub/GitLab issue).
// The Wait node's "External item status" source reads this record's status.
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { LoaderCircle } from 'lucide-vue-next'
import { api, type ExternalItem, type Job, type Project, type Provider } from '@/api'
import { t } from '@/i18n'
import { integrationLabel } from '@/lib/providers'
import { Input } from '@/components/ui/input'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{ project: Project; job: Job }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ linked: [job: Job] }>()

// Bitbucket issues are not supported (the server returns 422)
const LINKABLE: readonly Provider[] = ['jira', 'trello', 'azure-devops', 'github', 'gitlab']
const integrations = computed(() => props.project.integrations.filter(i => LINKABLE.includes(i.provider)))
const integrationId = ref('')
const query = ref('')
const items = ref<ExternalItem[]>([])
const loading = ref(false)
const loadError = ref<string | null>(null)
const linking = ref<string | null>(null)

const selected = computed(() => integrations.value.find(i => i.id === integrationId.value))

watch(open, (o) => {
  if (!o) return
  query.value = ''
  const cur = props.job.external?.integrationId
  integrationId.value = integrations.value.find(i => i.id === cur && i.scopes.length)?.id ?? integrations.value.find(i => i.scopes.length)?.id ?? ''
}, { immediate: true })

watch([open, integrationId], async ([o, iid]) => {
  items.value = []
  loadError.value = null
  if (!o || !iid || !selected.value?.scopes.length) return
  loading.value = true
  try {
    const list = await api.integrationItems(props.project.id, iid)
    if (iid === integrationId.value) items.value = list.filter(x => x.kind !== 'pr')
  } catch (e) {
    loadError.value = (e as Error).message
  } finally {
    loading.value = false
  }
})

const filtered = computed(() => {
  const q = query.value.trim().toLowerCase()
  return q ? items.value.filter(x => x.key.toLowerCase().includes(q) || x.title.toLowerCase().includes(q)) : items.value
})

async function link(item: ExternalItem) {
  linking.value = item.id
  try {
    const job = await api.linkExternal(props.project.id, props.job.id, { integrationId: integrationId.value, scope: item.scope, itemId: item.id, key: item.key })
    emit('linked', job)
    toast.success(t('jobs.toast.linked'))
    open.value = false
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    linking.value = null
  }
}
</script>

<template>
  <ResponsiveDialog v-model:open="open" :title="t('jobs.externalDialog.title')">
    <div class="space-y-2 px-5 pb-5">
      <label class="flex flex-col gap-1">
        <span class="text-[11px] font-medium text-muted-foreground">{{ t('jobs.externalDialog.integration') }}</span>
        <select v-model="integrationId" class="h-7 w-full rounded-md border bg-transparent px-2 text-xs shadow-xs">
          <option v-for="i in integrations" :key="i.id" :value="i.id" :disabled="!i.scopes.length">
            {{ integrationLabel(i) }}{{ i.scopes.length ? '' : ` (${t('jobs.externalDialog.noScopesShort')})` }}
          </option>
        </select>
      </label>
      <p v-if="!integrations.length || integrations.every(i => !i.scopes.length)" class="text-[11px] text-muted-foreground">{{ t('jobs.externalDialog.noScopes') }}</p>
      <template v-else>
        <Input v-model="query" class="h-7 text-xs" :placeholder="t('jobs.externalDialog.search')" />
        <div class="max-h-80 overflow-y-auto rounded-lg border">
          <p v-if="loading" class="flex items-center gap-1.5 px-3 py-2 text-[11px] text-muted-foreground"><LoaderCircle class="size-3.5 animate-spin" /> …</p>
          <p v-else-if="loadError" class="px-3 py-2 text-[11px] text-destructive">{{ loadError }}</p>
          <p v-else-if="!filtered.length" class="px-3 py-2 text-[11px] text-muted-foreground">{{ t('jobs.externalDialog.empty') }}</p>
          <ul v-else class="divide-y">
            <li v-for="x in filtered" :key="`${x.scope}/${x.id}`">
              <button
                type="button" class="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-accent/40 disabled:opacity-60"
                :disabled="!!linking" :aria-label="t('jobs.externalDialog.link', { key: x.key })" @click="link(x)"
              >
                <span class="shrink-0 font-mono text-[11px] text-muted-foreground">{{ x.key }}</span>
                <span class="min-w-0 flex-1 truncate text-[13px]">{{ x.title }}</span>
                <span v-if="x.status" class="shrink-0 rounded bg-muted px-1.5 py-px text-[11px] text-muted-foreground">{{ x.status }}</span>
                <LoaderCircle v-if="linking === x.id" class="size-3.5 shrink-0 animate-spin" />
              </button>
            </li>
          </ul>
        </div>
      </template>
    </div>
  </ResponsiveDialog>
</template>
