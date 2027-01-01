<script setup lang="ts">
import { Menu, Plus, Settings } from 'lucide-vue-next'
import { useRoute } from 'vue-router'
import { t } from '@/i18n'
import { Button } from '@/components/ui/button'
import BrandMark from '@/components/common/BrandMark.vue'
import ProjectSwitcher from './ProjectSwitcher.vue'

defineProps<{ withMenu?: boolean }>()
const emit = defineEmits<{ menu: [] }>()
const route = useRoute()
</script>

<template>
  <header class="sticky top-0 z-30 flex h-12 items-center gap-1 border-b bg-background/85 px-2 backdrop-blur-md [app-region:drag] sm:px-3 [&_a]:[app-region:no-drag] [&_button]:[app-region:no-drag]">
    <Button v-if="withMenu" variant="ghost" size="icon-sm" class="lg:hidden" :aria-label="t('common.openMenu')" @click="emit('menu')">
      <Menu />
    </Button>
    <RouterLink to="/projects" class="flex shrink-0 items-center rounded-md px-1 py-1 hover:bg-accent/60" :aria-label="t('nav.allProjects')">
      <BrandMark small />
    </RouterLink>
    <span class="mx-0.5 text-muted-foreground/40" aria-hidden="true">/</span>

    <!-- Project picker + new project + general settings -->
    <div class="flex min-w-0 items-center gap-0.5">
      <ProjectSwitcher />
      <Button variant="ghost" size="icon-sm" as-child>
        <RouterLink to="/new" :aria-label="t('nav.newProject')" :title="t('nav.newProject')"><Plus /></RouterLink>
      </Button>
      <Button variant="ghost" size="icon-sm" as-child :class="route.path === '/settings' && 'bg-accent'">
        <RouterLink to="/settings" :aria-label="t('nav.appSettings')" :title="t('nav.appSettings')"><Settings /></RouterLink>
      </Button>
    </div>
  </header>
</template>
