<script setup lang="ts">
// Topbar with project picker on top; compact project menu on the left on project pages.
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { t } from '@/i18n'
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet'
import TopBar from './TopBar.vue'
import SidebarNav from './SidebarNav.vue'

const route = useRoute()
const inProject = computed(() => !!route.params.id)
const mobileOpen = ref(false)
watch(() => route.fullPath, () => (mobileOpen.value = false))
</script>

<template>
  <div class="flex min-h-dvh flex-col">
    <TopBar :with-menu="inProject" @menu="mobileOpen = true" />
    <div class="flex-1" :class="inProject && 'lg:grid lg:grid-cols-[208px_minmax(0,1fr)]'">
      <aside v-if="inProject" class="sticky top-12 hidden h-[calc(100dvh-3rem)] overflow-y-auto border-r bg-sidebar lg:block">
        <SidebarNav />
      </aside>
      <main class="min-w-0">
        <slot />
      </main>
    </div>

    <Sheet v-if="inProject" v-model:open="mobileOpen">
      <SheetContent side="left" class="w-[78vw] max-w-[260px] gap-0 bg-sidebar p-0 pt-2">
        <SheetTitle class="sr-only">{{ t('common.menu') }}</SheetTitle>
        <SheetDescription class="sr-only">{{ t('nav.projectSettings') }}</SheetDescription>
        <SidebarNav />
      </SheetContent>
    </Sheet>
  </div>
</template>
