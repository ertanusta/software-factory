import { Folder, FolderGit2, Layers, LoaderCircle } from 'lucide-vue-next'
import type { Project } from '@/api'

/** Icon and color used in project lists */
export function projectIcon(p: Project) {
  if (p.analysis.status === 'running') return LoaderCircle
  return p.git.repos.length > 1 ? Layers : p.git.repos.length ? FolderGit2 : Folder
}

export function projectIconClass(p: Project) {
  if (p.analysis.status === 'running') return 'animate-spin text-primary'
  return p.git.repos.length ? 'text-success' : 'text-muted-foreground'
}
