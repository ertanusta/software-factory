<script setup lang="ts">
import { t } from '@/i18n'
import { computed } from 'vue'
import { CircleDot, GitBranch, GitCommitHorizontal, Globe } from 'lucide-vue-next'
import type { RepoInfo } from '@/api'
import { prettyRemote, relativeTime } from '@/lib/format'

const props = defineProps<{ git: RepoInfo; dense?: boolean }>()

const rows = computed(() => [
  { icon: GitBranch, label: t('git.branch'), value: props.git.branch ?? 'detached HEAD', mono: true },
  { icon: Globe, label: t('git.remote'), value: props.git.remoteUrl ? `${props.git.remoteName} · ${prettyRemote(props.git.remoteUrl)}` : t('git.noRemote'), mono: !!props.git.remoteUrl, muted: !props.git.remoteUrl },
  {
    icon: GitCommitHorizontal, label: t('git.lastCommit'),
    value: props.git.lastCommit ? props.git.lastCommit.message : t('git.noCommit'),
    meta: props.git.lastCommit ? `${props.git.lastCommit.hash} · ${props.git.lastCommit.author} · ${relativeTime(props.git.lastCommit.date)}` : undefined,
    muted: !props.git.lastCommit,
  },
  { icon: CircleDot, label: t('git.workspace'), value: props.git.dirty ? t('git.dirty') : t('git.clean'), warn: props.git.dirty },
])
</script>

<template>
  <dl class="grid gap-x-6" :class="dense ? 'gap-y-2.5' : 'gap-y-4 sm:grid-cols-2'">
    <div v-for="r in rows" :key="r.label" class="flex min-w-0 gap-3">
      <component :is="r.icon" class="mt-0.5 size-4 shrink-0 text-muted-foreground" />
      <div class="min-w-0">
        <dt class="text-xs text-muted-foreground">{{ r.label }}</dt>
        <dd
          class="truncate text-sm"
          :class="[r.mono && 'font-mono text-[13px]', r.muted && 'text-muted-foreground', r.warn && 'text-warning']"
          :title="r.value"
        >
          {{ r.value }}
        </dd>
        <dd v-if="r.meta" class="truncate font-mono text-xs text-muted-foreground">{{ r.meta }}</dd>
      </div>
    </div>
  </dl>
</template>
