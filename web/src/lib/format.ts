import { locale, t } from '@/i18n'

const units: [Intl.RelativeTimeFormatUnit, number][] = [
  ['year', 31536000], ['month', 2592000], ['week', 604800],
  ['day', 86400], ['hour', 3600], ['minute', 60], ['second', 1],
]

export function relativeTime(iso: string | null | undefined): string {
  if (!iso) return '—'
  const diff = (new Date(iso).getTime() - Date.now()) / 1000
  for (const [unit, secs] of units) {
    if (Math.abs(diff) >= secs || unit === 'second') {
      if (unit === 'second' && Math.abs(diff) < 30) return t('common.justNow')
      return new Intl.RelativeTimeFormat(locale(), { numeric: 'auto' }).format(Math.round(diff / secs), unit)
    }
  }
  return '—'
}

export function formatDate(iso: string | null | undefined): string {
  if (!iso) return '—'
  return new Intl.DateTimeFormat(locale(), { dateStyle: 'medium', timeStyle: 'short' }).format(new Date(iso))
}

/** /Users/x/Projects/a -> ~/Projects/a */
export function prettyPath(path: string, home?: string | null): string {
  if (home && (path === home || path.startsWith(home + '/'))) return '~' + path.slice(home.length)
  return path
}

/** git@github.com:acme/repo.git -> github.com/acme/repo */
export function prettyRemote(url: string | null | undefined): string {
  if (!url) return '—'
  return url
    .replace(/^git@([^:]+):/, '$1/')
    .replace(/^https?:\/\//, '')
    .replace(/\.git$/, '')
}

export function slugify(s: string): string {
  return s.trim().toLocaleLowerCase('tr').replace(/ı/g, 'i').normalize('NFKD')
    .replace(/[̀-ͯ]/g, '').replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '')
}

/** 1234567 -> "1,2 Mn" / "1.2M" */
export function compactNumber(n: number): string {
  return new Intl.NumberFormat(locale(), { notation: 'compact', maximumFractionDigits: 1 }).format(n)
}

export function formatCost(usd: number | null | undefined): string {
  if (usd == null) return '—'
  return new Intl.NumberFormat(locale(), { style: 'currency', currency: 'USD', minimumFractionDigits: 2, maximumFractionDigits: usd < 1 ? 3 : 2 }).format(usd)
}

/** 1536 -> "1,5 KB" */
export function formatBytes(n: number | null | undefined): string {
  if (n == null) return '—'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let i = 0
  let v = n
  while (v >= 1024 && i < units.length - 1) { v /= 1024; i++ }
  return `${new Intl.NumberFormat(locale(), { maximumFractionDigits: v < 10 && i > 0 ? 1 : 0 }).format(v)} ${units[i]}`
}

/** 12.34 -> "%12" / "12%"; one decimal below 10 */
export function formatPercent(v: number): string {
  return new Intl.NumberFormat(locale(), { style: 'percent', maximumFractionDigits: v < 10 ? 1 : 0 }).format(v / 100)
}

/** claude-opus-5-6 → "Opus", sonnet → "Sonnet"; if unrecognized the id is returned as is */
export function modelName(model: string | null | undefined): string {
  if (!model) return ''
  const m = model.toLowerCase().match(/(opus|sonnet|haiku|fable)/)
  return m ? m[1][0].toUpperCase() + m[1].slice(1) : model
}

/** "Model - effort" label of the running (else the last) session */
export function sessionModelLabel(sessions: { status: string; model: string | null; effort: string | null }[]): string {
  const s = [...sessions].reverse().find(x => x.status === 'running') ?? sessions[sessions.length - 1]
  if (!s?.model) return ''
  return s.effort ? `${modelName(s.model)} - ${s.effort}` : modelName(s.model)
}

/** Card meta line: empty parts are not joined with the separator (no "a · · b") */
export function joinMeta(parts: Array<string | null | undefined | false>, sep = ' · '): string {
  return parts.map(p => (typeof p === 'string' ? p.trim() : '')).filter(Boolean).join(sep)
}

/** Displayed path of a `<repo>:<path>` key: path only for the main repo (`.`), `<subproject>/<path>` for a subproject; git folder entries (`git:…`) as is */
export function pathLabel(key: string): string {
  if (key.startsWith('git:')) return key
  const i = key.indexOf(':')
  if (i < 0) return key
  const repo = key.slice(0, i)
  const path = key.slice(i + 1)
  return repo === '.' || repo === '' ? path : `${repo}/${path}`
}
