// UI info for integration providers: category, URL, account field, token help.
import type { Integration, Provider, RepoInfo, RepoLink } from '@/api'

export type ProviderCategory = 'code' | 'tracker'

export interface ProviderMeta {
  id: Provider
  label: string
  category: ProviderCategory
  /** Short letter mark and color (instead of the brand logo) */
  mark: string
  color: string
  /** Cloud URL used when left empty; without it the URL is required */
  cloudUrl?: string
  urlPlaceholder: string
  /** Those that can't be self-hosted, like Trello */
  fixedUrl?: boolean
  /** Account field: none, optional or required */
  account: 'none' | 'optional' | 'required'
  /** Token creation page (URL based on the provider URL) */
  tokenPage: (base: string, cloud: boolean, account?: string) => string
}

const trim = (u: string) => u.replace(/\/+$/, '')

export const PROVIDERS: ProviderMeta[] = [
  {
    id: 'github', label: 'GitHub', category: 'code', mark: 'GH', color: 'bg-[#24292f] text-white',
    cloudUrl: 'https://github.com', urlPlaceholder: 'https://github.com', account: 'none',
    tokenPage: (b, cloud) => `${cloud ? 'https://github.com' : trim(b)}/settings/personal-access-tokens/new`,
  },
  {
    id: 'gitlab', label: 'GitLab', category: 'code', mark: 'GL', color: 'bg-[#fc6d26] text-white',
    cloudUrl: 'https://gitlab.com', urlPlaceholder: 'https://gitlab.com', account: 'none',
    tokenPage: b => `${trim(b || 'https://gitlab.com')}/-/user_settings/personal_access_tokens`,
  },
  {
    id: 'bitbucket', label: 'Bitbucket', category: 'code', mark: 'BB', color: 'bg-[#0052cc] text-white',
    cloudUrl: 'https://bitbucket.org', urlPlaceholder: 'https://bitbucket.org', account: 'optional',
    tokenPage: (b, cloud) => cloud ? 'https://id.atlassian.com/manage-profile/security/api-tokens' : `${trim(b)}/plugins/servlet/access-tokens/manage`,
  },
  {
    id: 'jira', label: 'Jira', category: 'tracker', mark: 'JR', color: 'bg-[#2684ff] text-white',
    urlPlaceholder: 'https://sirket.atlassian.net', account: 'optional',
    tokenPage: (b, cloud) => cloud
      ? 'https://id.atlassian.com/manage-profile/security/api-tokens'
      : `${trim(b)}/secure/ViewProfile.jspa?selectedTab=com.atlassian.pats.pats-plugin:jira-user-personal-access-tokens`,
  },
  {
    id: 'trello', label: 'Trello', category: 'tracker', mark: 'TR', color: 'bg-[#0079bf] text-white',
    cloudUrl: 'https://trello.com', urlPlaceholder: 'https://trello.com', fixedUrl: true, account: 'required',
    tokenPage: (_b, _c, key) => key
      ? `https://trello.com/1/authorize?expiration=never&scope=read,write&response_type=token&name=Software%20Factory&key=${encodeURIComponent(key)}`
      : 'https://trello.com/power-ups/admin',
  },
  {
    id: 'azure-devops', label: 'Azure DevOps', category: 'tracker', mark: 'AZ', color: 'bg-[#0078d4] text-white',
    urlPlaceholder: 'https://dev.azure.com/kurulus', account: 'none',
    tokenPage: b => `${trim(b || 'https://dev.azure.com')}/_usersSettings/tokens`,
  },
]

export const providerMeta = (id: Provider) => PROVIDERS.find(p => p.id === id)!

/** Integration name in options: if the name already starts with the provider name it isn't repeated */
export function integrationLabel(i: { provider: Provider; name: string }): string {
  const label = providerMeta(i.provider).label
  const name = i.name.trim()
  if (!name || name.toLowerCase() === label.toLowerCase()) return label
  return name.toLowerCase().startsWith(label.toLowerCase()) ? name : `${label} · ${name}`
}

/** Whether the URL points to the cloud version (for help texts and the account field) */
export function isCloud(id: Provider, url: string): boolean {
  const host = hostOf(url)
  if (!host) return id !== 'jira' && id !== 'azure-devops'
  switch (id) {
    case 'github': return host === 'github.com'
    case 'gitlab': return host === 'gitlab.com'
    case 'bitbucket': return host === 'bitbucket.org'
    case 'jira': return host.endsWith('.atlassian.net') || host.endsWith('.jira.com')
    case 'trello': return true
    case 'azure-devops': return host === 'dev.azure.com' || host.endsWith('.visualstudio.com')
  }
}

export function hostOf(url: string): string {
  const raw = url.trim()
  if (!raw) return ''
  try {
    return new URL(raw.includes('://') ? raw : `https://${raw}`).hostname.toLowerCase()
  } catch {
    return ''
  }
}

// ---------- suggestions from git remotes ----------

export interface RemoteSuggestion {
  provider: Provider
  url: string
  host: string
  /** "owner/repo" (full path including subgroups on GitLab) */
  path: string
  repo: string
}

/** git@host:a/b.git, https://host/a/b.git, ssh://git@host:7999/a/b.git */
export function parseRemote(remote: string): { host: string; path: string } | null {
  const r = remote.trim()
  let host = ''
  let path = ''
  const scp = /^[\w.-]+@([^:/]+):(.+)$/.exec(r)
  if (scp && !r.includes('://')) {
    host = scp[1]!
    path = scp[2]!
  } else {
    try {
      const u = new URL(r)
      host = u.hostname
      path = u.pathname
    } catch {
      return null
    }
  }
  path = path.replace(/^\/+/, '').replace(/\.git$/, '').replace(/\/+$/, '')
  // Bitbucket Server: /scm/PROJ/repo
  path = path.replace(/^scm\//, '')
  host = host.toLowerCase()
  // Azure DevOps: dev.azure.com/org/proj/_git/repo, org.visualstudio.com/proj/_git/repo,
  // git@ssh.dev.azure.com:v3/org/proj/repo → scope "proj/repo", host dev.azure.com
  if (host === 'ssh.dev.azure.com' || host === 'vs-ssh.visualstudio.com') {
    const m = /^v3\/[^/]+\/([^/]+)\/([^/]+)$/.exec(path)
    if (!m) return null
    return { host: 'dev.azure.com', path: `${decodeURIComponent(m[1]!)}/${decodeURIComponent(m[2]!)}` }
  }
  if (host === 'dev.azure.com' || host.endsWith('.visualstudio.com')) {
    const parts = path.split('/')
    const g = parts.indexOf('_git')
    if (g < 1 || g + 1 >= parts.length) return null
    return { host: host === 'dev.azure.com' ? host : 'dev.azure.com', path: `${decodeURIComponent(parts[g - 1]!)}/${decodeURIComponent(parts[g + 1]!)}` }
  }
  if (!host || !path.includes('/')) return null
  return { host, path }
}

const CODE_PROVIDERS: readonly Provider[] = ['github', 'gitlab', 'bitbucket', 'azure-devops']

/** Whether the integration can be a repository link (can open PRs) */
export const isCodeIntegration = (i: Integration) => CODE_PROVIDERS.includes(i.provider)

/** Repository link suggestion from the repo's remote: first code integration with a matching host */
export function suggestRepoLink(repo: RepoInfo, integrations: Integration[]): RepoLink | null {
  const parsed = repo.remoteUrl ? parseRemote(repo.remoteUrl) : null
  if (!parsed) return null
  const host = parsed.host.replace(/^ssh\./, '')
  const match = integrations.find((i) => {
    if (!isCodeIntegration(i)) return false
    const ih = hostOf(i.url || providerMeta(i.provider).cloudUrl || '').replace(/^ssh\./, '')
    if (i.provider === 'azure-devops') return host === 'dev.azure.com' && (ih === 'dev.azure.com' || ih.endsWith('.visualstudio.com'))
    return ih === host
  })
  return match ? { repo: repo.relPath, integrationId: match.id, scope: parsed.path } : null
}

function guessProvider(host: string): Provider | null {
  if (host === 'github.com' || host.includes('github')) return 'github'
  if (host === 'gitlab.com' || host.includes('gitlab')) return 'gitlab'
  if (host === 'bitbucket.org' || host.includes('bitbucket')) return 'bitbucket'
  if (host === 'dev.azure.com') return 'azure-devops'
  return null
}

/** Code hosting services that can be connected, from the remotes in the project's repos */
export function suggestFromRemotes(repos: RepoInfo[]): RemoteSuggestion[] {
  const out: RemoteSuggestion[] = []
  for (const repo of repos) {
    const parsed = repo.remoteUrl ? parseRemote(repo.remoteUrl) : null
    if (!parsed) continue
    const provider = guessProvider(parsed.host)
    if (!provider) continue
    // ssh names like ssh.github.com are converted to the web address
    const host = parsed.host.replace(/^ssh\./, '')
    out.push({ provider, host, url: `https://${host}`, path: parsed.path, repo: repo.name })
  }
  return out
}

/** Opening settings of the integration modal */
export interface DialogPreset {
  provider?: Provider
  url?: string
  /** Paths to pre-check in the scope list (from remotes) */
  preselect?: string[]
  /** Integration to edit */
  edit?: Integration
  /** Open directly at the scope step */
  scopesOnly?: boolean
  category?: ProviderCategory
}
