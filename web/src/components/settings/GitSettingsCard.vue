<script setup lang="ts">
import { t } from '@/i18n'
import { computed, ref } from 'vue'
import { toast } from 'vue-sonner'
import { FolderGit2, GitBranch, LoaderCircle, RefreshCw, Sparkles } from 'lucide-vue-next'
import { api, type Project } from '@/api'
import { upsertProject } from '@/stores/app'
import { formatDate, relativeTime } from '@/lib/format'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Switch } from '@/components/ui/switch'
import RepoList from '@/components/common/RepoList.vue'
import RemoteApprovalBox from './RemoteApprovalBox.vue'
import RepoLinksSection from './RepoLinksSection.vue'

const props = defineProps<{ project: Project; highlight?: boolean }>()

const scanning = ref(false)
const toggling = ref(false)
const git = computed(() => props.project.git)
const count = computed(() => git.value.repos.length)

const sourceLabel = computed(() => t(`git.source.${git.value.source ?? 'manual'}`))

async function rescan() {
  scanning.value = true
  try {
    const before = count.value
    const p = await api.rescanGit(props.project.id)
    upsertProject(p)
    const after = p.git.repos.length
    if (after > before) toast.success(t('git.foundNew', { n: after - before }))
    else if (after) toast.success(t('git.updated'))
    else toast(t('git.noneFound'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    scanning.value = false
  }
}

async function setLinked(v: boolean) {
  toggling.value = true
  try {
    upsertProject(await api.updateProject(props.project.id, { gitLinked: v }))
    toast.success(v ? t('git.enabled') : t('git.disabledToast'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    toggling.value = false
  }
}
</script>

<template>
  <Card
    id="git"
    class="scroll-mt-24 gap-0 overflow-hidden rounded-2xl py-0 shadow-xs transition-shadow duration-700"
    :class="highlight && 'ring-4 ring-success/25'"
  >
    <CardHeader class="flex flex-row items-start gap-3 border-b px-5 py-5 sm:gap-4 sm:px-6">
      <span class="grid size-10 shrink-0 place-items-center rounded-xl" :class="count ? 'bg-success-soft text-success' : 'bg-muted text-muted-foreground'">
        <FolderGit2 class="size-5" />
      </span>
      <div class="min-w-0 flex-1 space-y-1">
        <div class="flex flex-wrap items-center gap-2">
          <CardTitle class="text-base">Git</CardTitle>
          <Badge v-if="count && git.linked" variant="outline" class="border-success/30 bg-success-soft text-success">
            <span class="size-1.5 rounded-full bg-success" /> {{ t('git.linked') }}
          </Badge>
          <Badge v-else-if="count" variant="outline" class="text-muted-foreground">{{ t('git.disabled') }}</Badge>
          <Badge v-else variant="outline" class="text-muted-foreground">{{ t('git.noRepo') }}</Badge>
        </div>
        <CardDescription>
          <template v-if="count">
            <template v-if="count > 1">{{ t('git.reposCount', { n: count }) }} · </template>{{ sourceLabel }} · {{ t('git.lastScan', { when: relativeTime(git.scannedAt) }) }}
          </template>
          <template v-else>{{ t('git.notFound') }}</template>
        </CardDescription>
      </div>
      <Button variant="outline" size="sm" class="size-9 shrink-0 px-0 sm:w-auto sm:px-3" :disabled="scanning" :aria-label="t('git.rescan')" @click="rescan">
        <LoaderCircle v-if="scanning" class="animate-spin" />
        <RefreshCw v-else />
        <span class="hidden sm:inline">{{ t('git.rescan') }}</span>
      </Button>
    </CardHeader>

    <CardContent class="px-5 py-5 sm:px-6">
      <Transition name="fade" mode="out-in">
        <div v-if="count" key="info" :class="!git.linked && 'opacity-60 transition-opacity'">
          <RepoList :repos="git.repos" :project-path="project.path" />
          <div class="mt-3 space-y-3">
            <RemoteApprovalBox :project-id="project.id" />
            <RepoLinksSection :project="project" />
          </div>
        </div>

        <div v-else key="empty" class="flex flex-col items-center px-4 py-6 text-center">
          <span class="grid size-12 place-items-center rounded-2xl bg-muted text-muted-foreground"><GitBranch class="size-5" /></span>
          <p class="mt-4 text-sm font-medium">{{ t('git.emptyTitle') }}</p>
          <p class="mt-1 max-w-sm text-sm text-muted-foreground">
            <i18n-t keypath="git.emptyBody" scope="global"><template #cmd><code class="rounded bg-muted px-1 py-0.5 font-mono text-xs">git init</code></template></i18n-t>
          </p>
        </div>
      </Transition>
    </CardContent>

    <div v-if="count" class="flex items-center gap-4 border-t bg-muted/30 px-5 py-4 sm:px-6">
      <Sparkles class="size-4 shrink-0 text-muted-foreground" />
      <label for="git-linked" class="min-w-0 flex-1 cursor-pointer">
        <span class="block text-sm font-medium">{{ t('git.integration') }}</span>
        <span class="block text-xs text-muted-foreground">{{ t('git.integrationHint') }}</span>
      </label>
      <Switch id="git-linked" :model-value="git.linked" :disabled="toggling" @update:model-value="setLinked" />
    </div>

    <p v-if="git.scannedAt" class="sr-only">{{ t('git.lastScan', { when: formatDate(git.scannedAt) }) }}</p>
  </Card>
</template>
