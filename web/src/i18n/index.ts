import { createI18n } from 'vue-i18n'
import tr from './tr'
import en from './en'

export type Locale = 'tr' | 'en'
const STORAGE_KEY = 'sf.locale'

function cached(): Locale {
  try {
    const v = localStorage.getItem(STORAGE_KEY)
    if (v === 'tr' || v === 'en') return v
  } catch { /* private window etc. */ }
  return navigator.language.toLowerCase().startsWith('tr') ? 'tr' : 'en'
}

export const i18n = createI18n({
  legacy: false,
  locale: cached(),
  fallbackLocale: 'en',
  messages: { tr, en },
  missingWarn: false,
  fallbackWarn: false,
})

/** Translation function usable outside components and inside `<script setup>` */
export const t = i18n.global.t

export const locale = () => i18n.global.locale.value as Locale

export function setLocale(l: Locale) {
  i18n.global.locale.value = l
  document.documentElement.lang = l
  try { localStorage.setItem(STORAGE_KEY, l) } catch { /* ignore */ }
}

document.documentElement.lang = locale()
