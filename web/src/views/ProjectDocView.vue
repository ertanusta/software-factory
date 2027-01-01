<script setup lang="ts">
// Project document (PROJECT.md) and subproject documents: read and edited.
// Document list and relations between subprojects on the left.
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { toast } from 'vue-sonner'
import { ArrowRight, FileText, GitFork, Layers } from 'lucide-vue-next'
import { t } from '@/i18n'
import { appState } from '@/stores/app'
import AppShell from '@/components/layout/AppShell.vue'
import DocEditor from '@/components/analysis/DocEditor.vue'

const MAIN = '.claude/PROJECT.md'
const route = useRoute()
const router = useRouter()
const id = computed(() => route.params.id as string)
const project = computed(() => appState.projects.find(p => p.id === id.value))
const a = computed(() => project.value?.analysis)
const subs = computed(() => a.value?.subprojects ?? [])
const relations = computed(() => a.value?.relations ?? [])

const docs = computed(() => [
  { path: MAIN, title: 'PROJECT.md', sub: t('doc.main'), role: null as string | null },
  ...subs.value.filter(s => s.docPath).map(s => ({ path: s.docPath!, title: s.name, sub: s.path, role: s.role })),
])
const current = computed(() => {
  const q = route.query.doc as string | undefined
  return docs.value.find(d => d.path === q) ?? docs.value[0]!
})
const dirty = ref(false)
function pick(path: string) {
  if (path === current.value.path) return
  if (dirty.value) {
    toast.warning(t('doc.unsavedSwitch'), {
      action: { label: t('claude.leaveDiscard'), onClick: () => { dirty.value = false; go(path) } },
    })
    return
  }
  go(path)
}
function go(path: string) {
  router.replace({ query: path === MAIN ? {} : { doc: path } })
}
// Clicking a subproject name opens its document
const subDoc = (name: string) => subs.value.find(s => s.name === name)?.docPath ?? null
watch(id, () => (dirty.value = false))
</script>

<template>
  <AppShell>
    <div class="w-full px-3 py-3 sm:px-5">
      <h1 class="mb-2 text-lg font-semibold tracking-tight sm:text-xl">{{ t('doc.title') }}</h1>

      <p v-if="!a?.docPath && a?.status !== 'done'" class="mb-2 rounded-md border border-dashed px-2.5 py-1.5 text-xs text-muted-foreground">{{ t('doc.empty') }}</p>

      <div class="grid items-start gap-3 lg:grid-cols-[260px_minmax(0,1fr)] 2xl:grid-cols-[300px_minmax(0,1fr)]">
        <aside class="space-y-3 lg:sticky lg:top-3">
          <!-- Documents -->
          <nav class="overflow-hidden rounded-xl border bg-card shadow-xs" :aria-label="t('doc.title')">
            <p class="flex items-center gap-1.5 border-b px-3 py-1.5 text-[11px] font-medium tracking-wide text-muted-foreground uppercase">
              <Layers class="size-3.5" /> {{ t('doc.documents') }}
            </p>
            <div class="space-y-0.5 p-1">
              <button
                v-for="d in docs" :key="d.path" type="button"
                class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-accent/60"
                :class="current.path === d.path && 'bg-brand-soft hover:bg-brand-soft'"
                @click="pick(d.path)"
              >
                <FileText class="size-3.5 shrink-0" :class="current.path === d.path ? 'text-primary' : 'text-muted-foreground'" />
                <span class="min-w-0 flex-1">
                  <span class="block truncate text-[13px]">{{ d.title }}</span>
                  <span class="block truncate font-mono text-[10px] text-muted-foreground">{{ d.sub }}</span>
                </span>
                <span v-if="d.role" class="shrink-0 rounded-full bg-brand-soft px-1.5 py-0.5 text-[10px] font-medium text-primary">{{ d.role }}</span>
              </button>
              <p v-if="subs.length && docs.length === 1" class="px-2 py-1 text-[11px] text-muted-foreground">{{ t('doc.noSubDocs') }}</p>
            </div>
          </nav>

          <!-- Relations -->
          <section v-if="relations.length" class="overflow-hidden rounded-xl border bg-card shadow-xs">
            <p class="flex items-center gap-1.5 border-b px-3 py-1.5 text-[11px] font-medium tracking-wide text-muted-foreground uppercase">
              <GitFork class="size-3.5" /> {{ t('doc.relations') }}
            </p>
            <ul class="divide-y">
              <li v-for="(r, i) in relations" :key="i" class="px-3 py-1.5">
                <p class="flex flex-wrap items-center gap-1 text-[12px] font-medium">
                  <button type="button" class="hover:underline disabled:no-underline" :disabled="!subDoc(r.from)" @click="subDoc(r.from) && pick(subDoc(r.from)!)">{{ r.from }}</button>
                  <ArrowRight class="size-3 text-muted-foreground" />
                  <button type="button" class="hover:underline disabled:no-underline" :disabled="!subDoc(r.to)" @click="subDoc(r.to) && pick(subDoc(r.to)!)">{{ r.to }}</button>
                  <span class="rounded bg-muted px-1 font-mono text-[10px] font-normal text-muted-foreground">{{ r.kind }}</span>
                </p>
                <p class="text-[11px] text-muted-foreground">{{ r.description }}</p>
              </li>
            </ul>
          </section>
        </aside>

        <DocEditor
          v-model:dirty="dirty"
          :project-id="id" :path="current.path" :title="current.title"
          :reload-key="a?.finishedAt"
          @open="(p) => docs.some(d => d.path === p) && pick(p)"
        />
      </div>
    </div>
  </AppShell>
</template>
