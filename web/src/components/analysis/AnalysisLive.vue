<script setup lang="ts">
import { t } from '@/i18n'
// Live state of the analysis agent. While the project is being inspected,
// shows the agent's latest steps as a stream.
import { computed, ref } from 'vue'
import { toast } from 'vue-sonner'
import { CircleCheck, LoaderCircle, RotateCcw, TriangleAlert } from 'lucide-vue-next'
import { api, type Project } from '@/api'
import { upsertProject } from '@/stores/app'
import { formatDuration, useNow } from '@/composables/useNow'
import { Button } from '@/components/ui/button'

const props = defineProps<{ project: Project; compact?: boolean }>()
const a = computed(() => props.project.analysis)
const now = useNow()

const elapsed = computed(() => {
  if (!a.value.startedAt) return null
  const end = a.value.finishedAt ? new Date(a.value.finishedAt).getTime() : now.value
  return formatDuration(end - new Date(a.value.startedAt).getTime())
})
const steps = computed(() => [...a.value.activity].reverse().slice(0, props.compact ? 3 : 6))
const modelLabel = computed(() => [a.value.model?.replace(/^claude-/, ''), a.value.effort].filter(Boolean).join(' · '))

const retrying = ref(false)
async function retry() {
  retrying.value = true
  try {
    upsertProject(await api.analyze(props.project.id))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    retrying.value = false
  }
}
</script>

<template>
  <div aria-live="polite">
    <!-- Running -->
    <div v-if="a.status === 'running'">
      <div class="flex items-center gap-3">
        <span class="relative grid size-9 shrink-0 place-items-center">
          <span class="absolute inset-0 animate-ping rounded-full bg-primary/20 [animation-duration:2s]" />
          <span class="relative grid size-9 place-items-center rounded-full bg-brand-soft text-primary">
            <LoaderCircle class="size-4.5 animate-spin [animation-duration:1.6s]" />
          </span>
        </span>
        <div class="min-w-0 flex-1">
          <p class="font-medium">{{ t('analysis.running') }}<span class="analysis-dots" aria-hidden="true" /></p>
          <p class="truncate text-xs text-muted-foreground">
            {{ t('analysis.runningHint') }}
          </p>
        </div>
        <span class="shrink-0 font-mono text-xs text-muted-foreground tabular-nums">{{ elapsed }}</span>
      </div>

      <TransitionGroup tag="ul" name="activity" class="relative mt-4 space-y-1.5 border-l border-border pl-4" :class="compact && 'mt-3'">
        <li
          v-for="(s, i) in steps" :key="s.at + s.text"
          class="relative truncate text-sm transition-opacity duration-500"
          :class="i === 0 ? 'text-foreground' : 'text-muted-foreground'"
          :style="{ opacity: i === 0 ? 1 : Math.max(0.35, 1 - i * 0.18) }"
        >
          <span
            class="absolute top-1/2 -left-[19px] size-1.5 -translate-y-1/2 rounded-full"
            :class="i === 0 ? 'bg-primary ring-4 ring-primary/15' : 'bg-border'"
          />
          {{ s.text }}
        </li>
      </TransitionGroup>

      <p v-if="!compact && modelLabel" class="mt-4 text-xs text-muted-foreground">
        {{ t('analysis.agent') }} <span class="font-mono">{{ modelLabel }}</span> · {{ t('analysis.readOnly') }}
      </p>
    </div>

    <!-- Done -->
    <div v-else-if="a.status === 'done'" class="flex gap-3">
      <CircleCheck class="mt-0.5 size-5 shrink-0 text-success" />
      <div class="min-w-0">
        <p class="font-medium">{{ t('analysis.done') }}</p>
        <p class="text-xs text-muted-foreground">
          {{ elapsed }}<template v-if="a.costUsd != null"> · ${{ a.costUsd.toFixed(2) }}</template>
          <template v-if="modelLabel"> · <span class="font-mono">{{ modelLabel }}</span></template>
        </p>
      </div>
    </div>

    <!-- Error -->
    <div v-else-if="a.status === 'failed'" class="flex flex-col gap-3 sm:flex-row sm:items-start">
      <div class="flex min-w-0 flex-1 gap-3">
        <TriangleAlert class="mt-0.5 size-5 shrink-0 text-destructive" />
        <div class="min-w-0">
          <p class="font-medium">{{ t('analysis.failed') }}</p>
          <p class="mt-0.5 line-clamp-3 text-sm break-words text-muted-foreground">{{ a.error }}</p>
        </div>
      </div>
      <Button variant="outline" size="sm" class="shrink-0 self-start" :disabled="retrying" @click="retry">
        <LoaderCircle v-if="retrying" class="animate-spin" /><RotateCcw v-else /> {{ t('common.retry') }}
      </Button>
    </div>

    <!-- Never started -->
    <div v-else class="flex flex-col gap-3 sm:flex-row sm:items-center">
      <p class="flex-1 text-sm text-muted-foreground">{{ t('analysis.idle') }}</p>
      <Button size="sm" class="self-start" :disabled="retrying" @click="retry">{{ t('analysis.start') }}</Button>
    </div>
  </div>
</template>

<style scoped>
.analysis-dots::after {
  content: '';
  display: inline-block;
  width: 1.2em;
  text-align: left;
  animation: dots 1.4s steps(4, end) infinite;
}
@keyframes dots {
  0% { content: ''; }
  25% { content: '.'; }
  50% { content: '..'; }
  75%, 100% { content: '...'; }
}
.activity-enter-active { transition: all 400ms var(--ease-soft); }
.activity-enter-from { opacity: 0; transform: translateY(-6px); }
.activity-leave-active { display: none; }
</style>
