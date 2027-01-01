<script setup lang="ts">
import { t } from '@/i18n'
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { ShieldCheck, X } from 'lucide-vue-next'
import type { Project } from '@/api'
import { appState, upsertProject } from '@/stores/app'
import { Button } from '@/components/ui/button'
import BrandMark from '@/components/common/BrandMark.vue'
import StepIndicator from '@/components/onboarding/StepIndicator.vue'
import ModeChoice from '@/components/onboarding/ModeChoice.vue'
import OpenExistingStep from '@/components/onboarding/OpenExistingStep.vue'
import CreateNewStep from '@/components/onboarding/CreateNewStep.vue'
import DoneStep from '@/components/onboarding/DoneStep.vue'

type Step = 'choose' | 'open' | 'create' | 'done'

const router = useRouter()
const route = useRoute()
// If coming from the choice on the Projects page, start directly at that step
const initial = route.query.mode
const step = ref<Step>(initial === 'open' || initial === 'create' ? initial : 'choose')
const openPath = ref<string>()
const created = ref<Project | null>(null)

const index = computed(() => ({ choose: 0, open: 1, create: 1, done: 2 })[step.value])
// A user who already has projects and came via "New project" gets a way out (not on the last step)
const canExit = computed(() => appState.projects.length > 0 && step.value !== 'done')

// Smooth scroll to the top of the content when the step changes (matters on phones)
const scroller = ref<HTMLElement>()
watch(step, () => scroller.value?.scrollTo({ top: 0, behavior: 'smooth' }))

function onDone(p: Project) {
  upsertProject(p)
  created.value = p
  step.value = 'done'
}

function openInstead(path: string) {
  openPath.value = path
  step.value = 'open'
}

function goToProject() {
  router.push(`/projects/${created.value!.id}`)
}
</script>

<template>
  <div class="grid min-h-dvh lg:grid-cols-[minmax(340px,400px)_1fr] 2xl:grid-cols-[460px_1fr]">
    <!-- Side panel: laptop and up -->
    <aside class="relative hidden flex-col overflow-hidden border-r bg-sidebar p-10 lg:flex 2xl:p-14">
      <div aria-hidden="true" class="pointer-events-none absolute -top-32 -left-24 size-96 rounded-full bg-primary/10 blur-3xl" />
      <div aria-hidden="true" class="pointer-events-none absolute -bottom-40 -right-24 size-96 rounded-full bg-success/10 blur-3xl" />

      <BrandMark class="relative" />
      <div class="relative mt-auto mb-auto py-12">
        <h2 class="text-xl font-semibold tracking-tight text-balance 2xl:text-2xl">{{ t('app.tagline') }}</h2>
        <p class="mt-3 text-sm leading-relaxed text-muted-foreground">
          {{ t('app.taglineSub') }}
        </p>
        <div class="mt-10">
          <StepIndicator :current="index" orientation="vertical" />
        </div>
      </div>
      <p class="relative flex items-center gap-2 text-xs text-muted-foreground">
        <ShieldCheck class="size-3.5" />
        {{ t('onboarding.safe') }}
      </p>
    </aside>

    <!-- Content -->
    <main ref="scroller" class="flex min-h-dvh min-w-0 flex-col lg:h-dvh lg:overflow-y-auto">
      <header class="sticky top-0 z-20 border-b bg-background/85 px-4 py-3 backdrop-blur-md sm:px-8 lg:hidden">
        <div class="mx-auto flex max-w-xl items-center gap-4">
          <BrandMark compact />
          <StepIndicator :current="index" orientation="horizontal" class="flex-1" />
          <Button v-if="canExit" variant="ghost" size="icon-sm" :aria-label="t('common.close')" @click="router.push('/projects')">
            <X />
          </Button>
        </div>
      </header>

      <div v-if="canExit" class="hidden justify-end px-8 pt-6 lg:flex">
        <Button variant="ghost" size="sm" @click="router.push('/projects')"><X /> {{ t('common.cancel') }}</Button>
      </div>

      <div class="flex flex-1 justify-center px-4 pt-8 sm:px-8 sm:pt-14 md:items-center md:py-12">
        <div class="w-full max-w-xl 2xl:max-w-2xl">
          <Transition name="step" mode="out-in">
            <ModeChoice v-if="step === 'choose'" @choose="(m) => { openPath = undefined; step = m }" />
            <OpenExistingStep v-else-if="step === 'open'" :key="openPath" :initial-path="openPath" @back="step = 'choose'" @done="onDone" />
            <CreateNewStep v-else-if="step === 'create'" @back="step = 'choose'" @done="onDone" @open-instead="openInstead" />
            <DoneStep v-else-if="created" :project="created" @continue="goToProject" />
          </Transition>
          <div class="h-6 sm:h-12" />
        </div>
      </div>
    </main>
  </div>
</template>
