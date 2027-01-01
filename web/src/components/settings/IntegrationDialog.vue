<script setup lang="ts">
// Add / edit an integration: provider → URL + account + token (verified on the server) → scope selection.
import { computed, ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { ArrowLeft, Check, ExternalLink, Eye, EyeOff, LoaderCircle, Search, ShieldAlert, TriangleAlert } from 'lucide-vue-next'
import { api, ApiError, type ExternalScope, type Project, type Provider } from '@/api'
import { t } from '@/i18n'
import { upsertProject } from '@/stores/app'
import { PROVIDERS, hostOf, isCloud, providerMeta, type DialogPreset } from '@/lib/providers'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'
import ProviderMark from './ProviderMark.vue'


const props = defineProps<{ project: Project; preset: DialogPreset | null }>()
const open = defineModel<boolean>('open', { default: false })

type Step = 'provider' | 'creds' | 'scopes'
const step = ref<Step>('provider')
const provider = ref<Provider>('github')
const name = ref('')
const url = ref('')
const account = ref('')
const token = ref('')
const showToken = ref(false)
const saving = ref(false)
const error = ref<string | null>(null)
const integrationId = ref<string | null>(null)

const meta = computed(() => providerMeta(provider.value))
const editing = computed(() => props.preset?.edit ?? null)
const cloud = computed(() => isCloud(provider.value, url.value || meta.value.cloudUrl || ''))
const insecure = computed(() => /^http:\/\//i.test(url.value.trim()) && !['localhost', '127.0.0.1'].includes(hostOf(url.value)))

watch(open, (v) => {
  if (!v) return
  const p = props.preset
  error.value = null
  token.value = ''
  showToken.value = false
  scopeQuery.value = ''
  if (p?.edit) {
    provider.value = p.edit.provider
    name.value = p.edit.name
    url.value = p.edit.url
    account.value = p.edit.account ?? ''
    integrationId.value = p.edit.id
    step.value = p.scopesOnly ? 'scopes' : 'creds'
    if (p.scopesOnly) loadScopes()
  } else {
    provider.value = p?.provider ?? 'github'
    name.value = ''
    url.value = p?.url ?? ''
    account.value = ''
    integrationId.value = null
    step.value = p?.provider ? 'creds' : 'provider'
  }
})

const categories = computed(() => {
  const only = props.preset?.category
  return (['code', 'tracker'] as const).filter(c => !only || c === only)
})
function pickProvider(id: Provider) {
  provider.value = id
  url.value = ''
  account.value = ''
  token.value = ''
  name.value = ''
  error.value = null
  step.value = 'creds'
}

// ---------- step 2: details ----------
const accountMode = computed(() => {
  const m = meta.value.account
  if (provider.value === 'jira') return cloud.value ? 'required' : 'none'
  if (provider.value === 'bitbucket') return cloud.value ? 'optional' : 'none'
  return m
})
// The saved token is sent only to the same URL; if the URL changes a new token is required
const urlChanged = computed(() => !!editing.value && url.value.trim().replace(/\/+$/, '') !== editing.value.url)
const canSubmit = computed(() =>
  !saving.value
  && (token.value.trim().length > 0 || (editing.value && !urlChanged.value))
  && (meta.value.cloudUrl || url.value.trim())
  && (accountMode.value !== 'required' || account.value.trim()),
)

async function submitCreds() {
  if (!canSubmit.value) return
  saving.value = true
  error.value = null
  try {
    let p: Project
    if (editing.value) {
      const e = editing.value
      p = await api.updateIntegration(props.project.id, e.id, {
        name: name.value.trim() || undefined,
        url: url.value.trim() !== e.url ? url.value.trim() : undefined,
        account: account.value.trim() !== (e.account ?? '') ? account.value.trim() : undefined,
        token: token.value.trim() || undefined,
      })
      upsertProject(p)
      toast.success(t('integrations.saved'))
      open.value = false
      return
    }
    p = await api.createIntegration(props.project.id, {
      provider: provider.value,
      name: name.value.trim() || undefined,
      url: meta.value.fixedUrl ? undefined : url.value.trim() || undefined,
      account: accountMode.value === 'none' ? undefined : account.value.trim() || undefined,
      token: token.value.trim(),
    })
    upsertProject(p)
    const created = p.integrations[p.integrations.length - 1]!
    integrationId.value = created.id
    toast.success(t('integrations.connected', { user: created.status.user ?? '' }))
    step.value = 'scopes'
    loadScopes()
  } catch (e) {
    error.value = (e as ApiError).message
  } finally {
    saving.value = false
  }
}

// ---------- step 3: scopes ----------
const scopes = ref<ExternalScope[]>([])
const scopesLoading = ref(false)
const scopeQuery = ref('')
const selected = ref<Set<string>>(new Set())

async function loadScopes() {
  if (!integrationId.value) return
  scopesLoading.value = true
  error.value = null
  const current = props.project.integrations.find(i => i.id === integrationId.value)
  try {
    scopes.value = await api.integrationScopes(props.project.id, integrationId.value)
    const pre = (props.preset?.preselect ?? []).map(x => x.toLowerCase())
    const ids = new Set(current?.scopes.map(s => s.id) ?? [])
    for (const s of scopes.value) {
      if (pre.includes(s.id.toLowerCase()) || pre.includes(s.name.toLowerCase())) ids.add(s.id)
    }
    selected.value = ids
  } catch (e) {
    error.value = (e as ApiError).message
  } finally {
    scopesLoading.value = false
  }
}

const filtered = computed(() => {
  const q = scopeQuery.value.trim().toLowerCase()
  const list = q ? scopes.value.filter(s => s.name.toLowerCase().includes(q)) : scopes.value
  // Selected ones on top
  return [...list].sort((a, b) => Number(selected.value.has(b.id)) - Number(selected.value.has(a.id)))
})
function toggleScope(id: string) {
  const s = new Set(selected.value)
  if (s.has(id)) s.delete(id)
  else s.add(id)
  selected.value = s
}

async function saveScopes() {
  if (!integrationId.value) return
  saving.value = true
  try {
    const chosen = scopes.value.filter(s => selected.value.has(s.id))
    upsertProject(await api.updateIntegration(props.project.id, integrationId.value, { scopes: chosen }))
    toast.success(t('integrations.scopesSaved', { n: chosen.length }))
    open.value = false
  } catch (e) {
    error.value = (e as ApiError).message
  } finally {
    saving.value = false
  }
}

const title = computed(() => {
  if (step.value === 'provider') return t('integrations.addTitle')
  if (step.value === 'scopes') return t(`integrations.scopeTitle.${meta.value.category}`, { provider: meta.value.label })
  return editing.value ? t('integrations.editTitle', { provider: meta.value.label }) : t('integrations.connectTitle', { provider: meta.value.label })
})
const description = computed(() => {
  if (step.value === 'provider') return t('integrations.addDesc')
  if (step.value === 'scopes') return t(`integrations.scopeDesc.${meta.value.category}`)
  return t('integrations.credsDesc')
})
</script>

<template>
  <ResponsiveDialog v-model:open="open" wide :title="title" :description="description">
    <!-- 1) Provider -->
    <div v-if="step === 'provider'" class="space-y-4 overflow-y-auto px-5 pb-5">
      <section v-for="c in categories" :key="c">
        <h3 class="mb-1.5 text-[11px] font-medium text-muted-foreground">{{ t(`integrations.categories.${c}`) }}</h3>
        <div class="grid gap-1.5 sm:grid-cols-3">
          <button
            v-for="p in PROVIDERS.filter(x => x.category === c)" :key="p.id" type="button"
            class="flex items-center gap-2.5 rounded-lg border px-2.5 py-2 text-left transition-colors hover:border-primary/40 hover:bg-accent/50"
            @click="pickProvider(p.id)"
          >
            <ProviderMark :provider="p.id" />
            <span class="min-w-0">
              <span class="block text-[13px] font-medium">{{ p.label }}</span>
              <span class="block truncate text-[11px] text-muted-foreground">{{ t(`integrations.hosting.${p.id}`) }}</span>
            </span>
          </button>
        </div>
      </section>
    </div>

    <!-- 2) Details -->
    <form v-else-if="step === 'creds'" class="flex min-h-0 flex-1 flex-col" @submit.prevent="submitCreds">
      <div class="min-h-0 flex-1 space-y-3 overflow-y-auto px-5 pb-4">
        <div class="flex items-center gap-2 rounded-lg bg-muted/50 px-2.5 py-2">
          <ProviderMark :provider="provider" />
          <div class="min-w-0 flex-1 text-xs">
            <p class="font-medium">{{ meta.label }} <span v-if="url.trim() || meta.cloudUrl" class="font-normal text-muted-foreground">· {{ cloud ? t('integrations.cloud') : t('integrations.selfHosted') }}</span></p>
            <p class="text-muted-foreground">{{ t(`integrations.hosting.${provider}`) }}</p>
          </div>
          <Button v-if="!editing" type="button" variant="ghost" size="sm" class="h-7 px-2 text-xs" @click="step = 'provider'">
            <ArrowLeft class="size-3.5" /> {{ t('integrations.change') }}
          </Button>
        </div>

        <div v-if="!meta.fixedUrl" class="space-y-1">
          <Label for="in-url" class="text-xs">
            {{ t('integrations.url') }}
            <span v-if="meta.cloudUrl" class="font-normal text-muted-foreground">({{ t('integrations.urlOptional') }})</span>
          </Label>
          <Input id="in-url" v-model="url" class="h-9 font-mono text-base sm:text-[13px]" :placeholder="meta.urlPlaceholder" autocomplete="off" spellcheck="false" />
          <p class="text-[11px] text-muted-foreground">{{ t(`integrations.urlHint.${provider}`) }}</p>
          <p v-if="insecure" class="flex items-center gap-1 text-[11px] text-warning"><TriangleAlert class="size-3" /> {{ t('integrations.insecure') }}</p>
        </div>

        <div v-if="accountMode !== 'none'" class="space-y-1">
          <Label for="in-account" class="text-xs">
            {{ t(`integrations.account.${provider}`) }}
            <span v-if="accountMode === 'optional'" class="font-normal text-muted-foreground">({{ t('common.optional') }})</span>
          </Label>
          <Input id="in-account" v-model="account" class="h-9 text-base sm:text-[13px]" autocomplete="off" spellcheck="false" :placeholder="provider === 'trello' ? '0123…cdef' : 'ad@sirket.com'" />
          <p class="text-[11px] text-muted-foreground">{{ t(`integrations.accountHint.${provider}`) }}</p>
        </div>

        <div class="space-y-1">
          <div class="flex items-baseline justify-between gap-2">
            <Label for="in-token" class="text-xs">{{ t(`integrations.tokenLabel.${provider}`) }}</Label>
            <a
              :href="meta.tokenPage(url || meta.cloudUrl || '', cloud, account)" target="_blank" rel="noopener noreferrer"
              class="flex items-center gap-1 text-[11px] text-primary hover:underline"
            >
              {{ t('integrations.createToken') }} <ExternalLink class="size-3" />
            </a>
          </div>
          <div class="relative">
            <Input
              id="in-token" v-model="token" :type="showToken ? 'text' : 'password'"
              class="h-9 pr-9 font-mono text-base sm:text-[13px]" autocomplete="new-password" spellcheck="false"
              :placeholder="editing?.tokenHint && !urlChanged ? t('integrations.tokenKeep', { hint: editing.tokenHint }) : ''"
            />
            <button
              type="button" class="absolute top-1/2 right-2 -translate-y-1/2 text-muted-foreground hover:text-foreground"
              :aria-label="showToken ? t('integrations.hideToken') : t('integrations.showToken')" @click="showToken = !showToken"
            >
              <EyeOff v-if="showToken" class="size-4" /><Eye v-else class="size-4" />
            </button>
          </div>
          <p class="text-[11px] text-muted-foreground">{{ t(`integrations.tokenHelp.${provider}`) }}</p>
          <p v-if="urlChanged && !token.trim()" class="text-[11px] text-warning">{{ t('integrations.tokenReenter') }}</p>
        </div>

        <div class="space-y-1">
          <Label for="in-name" class="text-xs">{{ t('integrations.name') }} <span class="font-normal text-muted-foreground">({{ t('common.optional') }})</span></Label>
          <Input id="in-name" v-model="name" class="h-9 text-base sm:text-[13px]" :placeholder="meta.label" autocomplete="off" />
        </div>

        <p class="flex gap-1.5 rounded-md bg-muted/50 px-2.5 py-2 text-[11px] text-muted-foreground">
          <ShieldAlert class="mt-px size-3.5 shrink-0" /> {{ t('integrations.storage') }}
        </p>
        <p v-if="error" class="rounded-md border border-destructive/30 bg-destructive/5 px-2.5 py-2 text-xs text-destructive">{{ error }}</p>
      </div>
      <div class="flex justify-end gap-2 border-t bg-card px-5 py-2.5 pb-[max(0.625rem,env(safe-area-inset-bottom))]">
        <Button type="button" variant="ghost" size="sm" class="h-8" @click="open = false">{{ t('common.cancel') }}</Button>
        <Button type="submit" size="sm" class="h-8" :disabled="!canSubmit">
          <LoaderCircle v-if="saving" class="size-3.5 animate-spin" />
          {{ saving ? t('integrations.verifying') : editing ? t('integrations.saveVerify') : t('integrations.connect') }}
        </Button>
      </div>
    </form>

    <!-- 3) Scopes -->
    <div v-else class="flex min-h-0 flex-1 flex-col">
      <div class="space-y-2 px-5 pb-2">
        <div class="relative">
          <Search class="absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
          <Input v-model="scopeQuery" class="h-8 pl-8 text-base sm:text-[13px]" :placeholder="t('integrations.scopeSearch')" />
        </div>
        <p class="text-[11px] text-muted-foreground">{{ t('integrations.selectedCount', { n: selected.size, total: scopes.length }) }}</p>
      </div>
      <div class="min-h-40 flex-1 overflow-y-auto px-5 pb-3">
        <div v-if="scopesLoading" class="flex items-center gap-2 py-6 text-xs text-muted-foreground"><LoaderCircle class="size-3.5 animate-spin" /> {{ t('integrations.scopesLoading') }}</div>
        <p v-else-if="error" class="rounded-md border border-destructive/30 bg-destructive/5 px-2.5 py-2 text-xs text-destructive">{{ error }}</p>
        <p v-else-if="!filtered.length" class="py-6 text-center text-xs text-muted-foreground">{{ t('integrations.noScopes') }}</p>
        <ul v-else class="divide-y rounded-lg border">
          <li v-for="s in filtered" :key="s.id">
            <button type="button" class="flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-[13px] hover:bg-accent/50" @click="toggleScope(s.id)">
              <span class="grid size-3.5 shrink-0 place-items-center rounded-[3px] border" :class="selected.has(s.id) && 'border-primary bg-primary text-primary-foreground'">
                <Check v-if="selected.has(s.id)" class="size-2.5" />
              </span>
              <span class="min-w-0 flex-1 truncate font-mono text-xs">{{ s.name }}</span>
            </button>
          </li>
        </ul>
      </div>
      <div class="flex justify-end gap-2 border-t bg-card px-5 py-2.5 pb-[max(0.625rem,env(safe-area-inset-bottom))]">
        <Button type="button" variant="ghost" size="sm" class="h-8" @click="open = false">{{ t('integrations.later') }}</Button>
        <Button size="sm" class="h-8" :disabled="saving || scopesLoading" @click="saveScopes">
          <LoaderCircle v-if="saving" class="size-3.5 animate-spin" /> {{ t('integrations.saveScopes') }}
        </Button>
      </div>
    </div>
  </ResponsiveDialog>
</template>
