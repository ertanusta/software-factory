import { createApp } from 'vue'
import 'vue-sonner/style.css'
import './style.css'
import App from './App.vue'
import { router } from './router'
import { i18n } from './i18n'
import { onOpenJob } from './stores/notify'

onOpenJob(path => router.push(path))
createApp(App).use(i18n).use(router).mount('#app')

// Installable as a separate app on desktop and phone (PWA)
if ('serviceWorker' in navigator && import.meta.env.PROD) {
  window.addEventListener('load', () => navigator.serviceWorker.register('/sw.js').catch(() => {}))
}
