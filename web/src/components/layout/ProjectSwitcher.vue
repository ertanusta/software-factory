<script setup lang="ts">
// Small project picker in the topbar: switch between projects from a dropdown.
import { computed } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { Check, ChevronsUpDown, LayoutGrid } from 'lucide-vue-next'
import { t } from '@/i18n'
import { appState } from '@/stores/app'
import { projectIcon, projectIconClass } from '@/lib/projectStatus'
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'

const route = useRoute()
const router = useRouter()
const current = computed(() => appState.projects.find(p => p.id === route.params.id))
const sorted = computed(() => [...appState.projects].sort((a, b) => a.name.localeCompare(b.name)))
</script>

<template>
  <DropdownMenu>
    <DropdownMenuTrigger
      class="flex h-8 min-w-0 max-w-[48vw] items-center gap-1.5 rounded-md px-2 text-sm transition-colors hover:bg-accent data-[state=open]:bg-accent sm:max-w-64"
      :aria-label="t('nav.switchProject')"
    >
      <template v-if="current">
        <component :is="projectIcon(current)" class="size-3.5 shrink-0" :class="projectIconClass(current)" />
        <span class="truncate font-medium">{{ current.name }}</span>
      </template>
      <span v-else class="truncate text-muted-foreground">{{ t('nav.allProjects') }}</span>
      <ChevronsUpDown class="size-3.5 shrink-0 text-muted-foreground" />
    </DropdownMenuTrigger>

    <DropdownMenuContent align="start" class="w-64">
      <DropdownMenuLabel class="text-xs font-normal text-muted-foreground">{{ t('nav.projects') }}</DropdownMenuLabel>
      <DropdownMenuItem v-for="p in sorted" :key="p.id" class="gap-2" @select="router.push(`/projects/${p.id}`)">
        <component :is="projectIcon(p)" class="size-3.5" :class="projectIconClass(p)" />
        <span class="min-w-0 flex-1 truncate">{{ p.name }}</span>
        <Check v-if="p.id === current?.id" class="size-3.5 text-primary" />
      </DropdownMenuItem>
      <DropdownMenuSeparator />
      <DropdownMenuItem class="gap-2" @select="router.push('/projects')">
        <LayoutGrid class="size-3.5" /> {{ t('nav.allProjects') }}
      </DropdownMenuItem>
    </DropdownMenuContent>
  </DropdownMenu>
</template>
