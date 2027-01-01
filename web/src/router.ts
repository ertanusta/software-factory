import { createRouter, createWebHistory } from 'vue-router'
import { loadApp } from '@/stores/app'

export const router = createRouter({
  history: createWebHistory(),
  routes: [
    { path: '/', redirect: '/projects' },
    { path: '/projects', component: () => import('@/views/ProjectsView.vue') },
    // Starts directly at the matching step with ?mode=open|create
    { path: '/new', component: () => import('@/views/OnboardingView.vue') },
    { path: '/welcome', redirect: '/new' },
    { path: '/settings', component: () => import('@/views/AppSettingsView.vue') },
    { path: '/projects/:id', component: () => import('@/views/ProjectDashboardView.vue') },
    { path: '/projects/:id/jobs', component: () => import('@/views/ProjectJobsView.vue') },
    { path: '/projects/:id/doc', component: () => import('@/views/ProjectDocView.vue') },
    { path: '/projects/:id/memory', component: () => import('@/views/ProjectMemoryView.vue') },
    { path: '/projects/:id/settings', component: () => import('@/views/ProjectSettingsView.vue') },
    { path: '/:pathMatch(.*)*', redirect: '/projects' },
  ],
})

router.beforeEach(async () => {
  await loadApp()
})
