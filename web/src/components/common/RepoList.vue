<script setup lang="ts">
import { t } from '@/i18n'
// Single repo: detailed view. Several repos (e.g. 6 repos in one folder): compact list.
import { FolderGit2 } from 'lucide-vue-next'
import type { RepoInfo } from '@/api'
import { appState } from '@/stores/app'
import { prettyPath, prettyRemote, relativeTime } from '@/lib/format'
import GitDetails from './GitDetails.vue'

const props = defineProps<{ repos: RepoInfo[]; projectPath: string; dense?: boolean }>()

const label = (r: RepoInfo) => (r.relPath === '.' ? (r.root === props.projectPath ? t('common.root') : t('common.parentRepo')) : r.relPath)
</script>

<template>
  <div v-if="repos.length === 1">
    <p v-if="repos[0]!.root !== projectPath" class="mb-3 rounded-md bg-background/60 px-3 py-2 text-xs text-muted-foreground">
      {{ t('git.insideRepo') }}
      <span class="font-mono text-foreground">{{ prettyPath(repos[0]!.root, appState.home?.home) }}</span>
    </p>
    <GitDetails :git="repos[0]!" :dense="dense" />
  </div>

  <ul v-else class="-mx-1 divide-y divide-border/70">
    <li v-for="r in repos" :key="r.root" class="flex min-w-0 gap-3 px-1 py-3 first:pt-0 last:pb-0">
      <FolderGit2 class="mt-0.5 size-4 shrink-0 text-success" />
      <div class="min-w-0 flex-1">
        <div class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5">
          <span class="truncate text-sm font-medium">{{ r.name }}</span>
          <span v-if="label(r) !== r.name" class="truncate font-mono text-xs text-muted-foreground">{{ label(r) }}</span>
          <span class="ml-auto flex shrink-0 items-center gap-1.5 font-mono text-xs text-muted-foreground">
            <span v-if="r.dirty" class="size-1.5 rounded-full bg-warning" :title="t('git.dirty')" />
            {{ r.branch ?? 'HEAD' }}
          </span>
        </div>
        <p class="mt-0.5 truncate text-xs text-muted-foreground">
          <span class="font-mono">{{ r.remoteUrl ? prettyRemote(r.remoteUrl) : t('git.noRemoteShort') }}</span>
          <template v-if="r.lastCommit"> · {{ relativeTime(r.lastCommit.date) }}</template>
        </p>
      </div>
    </li>
  </ul>
</template>
