<script setup lang="ts">
// Last report of the test stage: result, fix round, failure list, report; earlier runs in a collapsed list.
import { computed } from 'vue'
import { ArrowLeftRight, LoaderCircle } from 'lucide-vue-next'
import type { CheckRun, Job } from '@/api'
import { t } from '@/i18n'
import { relativeTime } from '@/lib/format'
import { canRework as canReworkJob } from '@/lib/stages'
import { Button } from '@/components/ui/button'
import MarkdownDoc from '@/components/analysis/MarkdownDoc.vue'

const props = defineProps<{ job: Job; maxRounds: number; busy: boolean }>()
const emit = defineEmits<{ rework: [] }>()

const checks = computed(() => (props.job.checks ?? []).filter(c => c.stage === 'test'))
const last = computed<CheckRun | null>(() => checks.value[checks.value.length - 1] ?? null)
const previous = computed(() => checks.value.slice(0, -1).reverse())
const canRework = computed(() => props.job.stage === 'test' && canReworkJob(props.job))
const badge = (c: CheckRun) => (c.passed ? 'bg-success/15 text-success' : 'bg-destructive/15 text-destructive')
</script>

<template>
  <div class="h-full overflow-y-auto px-3 py-3 sm:px-4">
    <p v-if="!last" class="text-[13px] text-muted-foreground">{{ t('jobs.test.empty') }}</p>
    <template v-else>
      <div class="flex flex-wrap items-center gap-2 text-[11px]">
        <span class="rounded px-1.5 py-0.5 font-medium" :class="badge(last)">{{ last.passed ? t('jobs.test.passed') : t('jobs.test.failed') }}</span>
        <span class="text-muted-foreground tabular-nums">{{ t('jobs.test.round', { n: job.fixRounds ?? 0, max: maxRounds }) }}</span>
        <span class="text-muted-foreground">· {{ relativeTime(last.at) }}</span>
        <Button v-if="canRework" size="sm" class="ml-auto h-7 px-2 text-xs" :disabled="busy" @click="emit('rework')">
          <LoaderCircle v-if="busy" class="size-3.5 animate-spin" /><ArrowLeftRight v-else class="size-3.5" /> {{ t('jobs.test.rework') }}
        </Button>
      </div>

      <div v-if="last.failures.length" class="mt-2.5">
        <p class="text-[11px] font-medium text-muted-foreground">{{ t('jobs.test.failures', { n: last.failures.length }) }}</p>
        <ol class="mt-1 list-decimal space-y-1 pl-5 text-[13px]">
          <li v-for="(f, i) in last.failures" :key="i" class="break-words whitespace-pre-wrap">{{ f }}</li>
        </ol>
      </div>

      <div class="mt-2.5 rounded-lg border px-3 py-2 text-[13px]">
        <p class="mb-1 text-[11px] font-medium text-muted-foreground">{{ t('jobs.test.report') }}</p>
        <MarkdownDoc compact :source="last.report" />
      </div>

      <details v-if="previous.length" class="mt-2.5 rounded-lg border px-2.5 py-1.5">
        <summary class="cursor-pointer text-xs font-medium">{{ t('jobs.test.previous', { n: previous.length }) }}</summary>
        <ul class="mt-1.5 space-y-1 border-t pt-1.5">
          <li v-for="c in previous" :key="c.id" class="flex items-center gap-2 text-[11px]">
            <span class="shrink-0 rounded px-1.5 py-0.5 font-medium" :class="badge(c)">{{ c.passed ? t('jobs.test.passed') : t('jobs.test.failed') }}</span>
            <span class="shrink-0 text-muted-foreground tabular-nums">{{ t('jobs.test.roundShort', { n: c.round }) }}</span>
            <span class="min-w-0 flex-1 truncate">{{ c.failures[0] ?? c.report.split('\n')[0] }}</span>
            <span class="shrink-0 text-muted-foreground">{{ relativeTime(c.at) }}</span>
          </li>
        </ul>
      </details>
    </template>
  </div>
</template>
