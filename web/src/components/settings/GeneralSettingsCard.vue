<script setup lang="ts">
import { t } from '@/i18n'
import { ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { useClipboard } from '@vueuse/core'
import { Check, Copy, LoaderCircle } from 'lucide-vue-next'
import { api, type Project } from '@/api'
import { appState, upsertProject } from '@/stores/app'
import { formatDate, prettyPath } from '@/lib/format'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'

const props = defineProps<{ project: Project }>()

const name = ref(props.project.name)
watch(() => props.project.name, v => (name.value = v))
const saving = ref(false)
const { copy, copied } = useClipboard({ copiedDuring: 1500 })

async function save() {
  if (!name.value.trim() || name.value === props.project.name) return
  saving.value = true
  try {
    upsertProject(await api.updateProject(props.project.id, { name: name.value }))
    toast.success(t('settings.nameUpdated'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <Card class="min-w-0 gap-0 rounded-2xl py-0 shadow-xs">
    <CardHeader class="border-b px-5 py-5 sm:px-6">
      <CardTitle class="text-base">{{ t('settings.general') }}</CardTitle>
      <CardDescription>{{ t('settings.generalDesc') }}</CardDescription>
    </CardHeader>
    <CardContent class="space-y-6 px-5 py-5 sm:px-6">
      <form class="space-y-2" @submit.prevent="save">
        <Label for="project-name">{{ t('settings.name') }}</Label>
        <div class="flex gap-2">
          <Input id="project-name" v-model="name" class="h-10" />
          <Transition name="fade">
            <Button v-if="name.trim() && name !== project.name" type="submit" class="h-10" :disabled="saving">
              <LoaderCircle v-if="saving" class="animate-spin" /> {{ t('common.save') }}
            </Button>
          </Transition>
        </div>
      </form>

      <div class="space-y-2">
        <Label>{{ t('settings.location') }}</Label>
        <div class="flex h-10 items-center gap-2 rounded-md border bg-muted/40 pr-1 pl-3">
          <span class="min-w-0 flex-1 truncate font-mono text-[13px]" :title="project.path">
            {{ prettyPath(project.path, appState.home?.home) }}
          </span>
          <Button variant="ghost" size="icon-sm" :aria-label="copied ? t('common.copied') : t('settings.copyPath')" @click="copy(project.path)">
            <Check v-if="copied" class="text-success" />
            <Copy v-else />
          </Button>
        </div>
      </div>

      <p class="text-xs text-muted-foreground">{{ t('settings.added', { when: formatDate(project.createdAt) }) }}</p>
    </CardContent>
  </Card>
</template>
