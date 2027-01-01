<script setup lang="ts">
// Autonomous mode: takes effect at once, on its own endpoint; turning it on is confirmed
import { ref } from 'vue'
import { toast } from 'vue-sonner'
import { Bot, LoaderCircle } from 'lucide-vue-next'
import { api, type Project } from '@/api'
import { t } from '@/i18n'
import { upsertProject } from '@/stores/app'
import { Button } from '@/components/ui/button'
import ResponsiveDialog from '@/components/common/ResponsiveDialog.vue'

const props = defineProps<{ project: Project }>()
const asking = ref(false)
const busy = ref(false)
const points = ['does', 'asks', 'risk'] as const

async function set(enabled: boolean) {
  busy.value = true
  try {
    upsertProject(await api.setAutonomous(props.project.id, enabled))
    asking.value = false
    toast.success(t(enabled ? 'autonomous.turnedOn' : 'autonomous.turnedOff'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <div>
    <button
      type="button" role="switch" class="flex w-full items-start gap-2 rounded-lg border px-3 py-2 text-left transition-colors hover:bg-accent/40" :class="project.pipeline.autonomous && 'border-warning/50 bg-warning/5'"
      :aria-checked="!!project.pipeline.autonomous" :aria-label="t('autonomous.title')" :disabled="busy" data-testid="autonomous"
      @click="project.pipeline.autonomous ? set(false) : (asking = true)"
    >
      <Bot class="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
      <span class="min-w-0 flex-1">
        <span class="block text-[13px] font-medium">{{ t('autonomous.title') }}</span>
        <span class="block text-[11px] text-pretty text-muted-foreground">{{ t('autonomous.hint') }}</span>
      </span>
      <span class="mt-0.5 flex h-4 w-7 shrink-0 items-center rounded-full p-0.5 transition-colors" :class="project.pipeline.autonomous ? 'bg-warning' : 'bg-muted'">
        <span class="size-3 rounded-full bg-background shadow transition-transform" :class="project.pipeline.autonomous && 'translate-x-3'" />
      </span>
    </button>
    <ResponsiveDialog v-model:open="asking" :title="t('autonomous.confirmTitle')" :description="t('autonomous.confirm')">
      <ul class="list-disc space-y-1.5 px-5 pb-4 pl-9 text-[13px] text-pretty sm:px-6 sm:pl-10">
        <li v-for="p in points" :key="p">{{ t(`autonomous.${p}`) }}</li>
      </ul>
      <div class="flex flex-col-reverse gap-2 px-5 pb-6 sm:flex-row sm:justify-end sm:px-6">
        <Button variant="ghost" size="sm" class="h-8" @click="asking = false">{{ t('common.cancel') }}</Button>
        <Button size="sm" class="h-8 bg-warning text-white hover:bg-warning/90" :disabled="busy" @click="set(true)"><LoaderCircle v-if="busy" class="size-3.5 animate-spin" /> {{ t('autonomous.turnOn') }}</Button>
      </div>
    </ResponsiveDialog>
  </div>
</template>
