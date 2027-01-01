<script setup lang="ts">
// Software Factory general settings (the ⚙ button in the topbar)
import { ref } from 'vue'
import { toast } from 'vue-sonner'
import { Check, Languages, LoaderCircle } from 'lucide-vue-next'
import { t, type Locale } from '@/i18n'
import { appState, updateSettings } from '@/stores/app'
import AppShell from '@/components/layout/AppShell.vue'
import MemoryModelsCard from '@/components/settings/MemoryModelsCard.vue'
import NotificationsCard from '@/components/settings/NotificationsCard.vue'
import UsageCard from '@/components/settings/UsageCard.vue'
import UpdateCard from '@/components/settings/UpdateCard.vue'

const languages: { code: Locale; label: string; native: string }[] = [
  { code: 'tr', label: 'Türkçe', native: 'TR' },
  { code: 'en', label: 'English', native: 'EN' },
]
const saving = ref<Locale | null>(null)

async function choose(code: Locale) {
  if (appState.settings?.language === code || saving.value) return
  saving.value = code
  try {
    await updateSettings({ language: code })
    toast.success(t('appSettings.languageSaved'))
  } catch (e) {
    toast.error((e as Error).message)
  } finally {
    saving.value = null
  }
}
</script>

<template>
  <AppShell>
    <div class="w-full space-y-3 px-3 py-4 sm:px-5">
      <header>
        <h1 class="text-lg font-semibold tracking-tight sm:text-xl">{{ t('appSettings.title') }}</h1>
        <p class="text-[13px] text-muted-foreground">{{ t('appSettings.subtitle') }}</p>
      </header>

      <section class="rounded-xl border bg-card p-3 shadow-xs sm:p-4">
        <h2 class="flex items-center gap-1.5 text-[13px] font-medium"><Languages class="size-3.5" /> {{ t('appSettings.language') }}</h2>
        <p class="mt-0.5 text-xs text-muted-foreground">{{ t('appSettings.languageHint') }}</p>

        <div class="mt-3 grid grid-cols-2 gap-2 lg:max-w-xl" role="radiogroup" :aria-label="t('appSettings.language')">
          <button
            v-for="l in languages" :key="l.code" type="button" role="radio"
            :aria-checked="appState.settings?.language === l.code"
            class="flex h-11 items-center gap-2.5 rounded-lg border px-3 text-left text-sm transition-all hover:bg-accent/50 aria-checked:border-primary/50 aria-checked:bg-brand-soft aria-checked:ring-2 aria-checked:ring-primary/15"
            @click="choose(l.code)"
          >
            <span class="grid h-5 w-7 place-items-center rounded bg-muted font-mono text-[10px] font-semibold">{{ l.native }}</span>
            <span class="flex-1 font-medium">{{ l.label }}</span>
            <LoaderCircle v-if="saving === l.code" class="size-3.5 animate-spin text-muted-foreground" />
            <Check v-else-if="appState.settings?.language === l.code" class="size-3.5 text-primary" />
          </button>
        </div>
        <p class="mt-2.5 text-[11px] text-muted-foreground">{{ t('appSettings.languageNote') }}</p>
      </section>

      <NotificationsCard />
      <UsageCard />
      <MemoryModelsCard />
      <UpdateCard />
    </div>
  </AppShell>
</template>
