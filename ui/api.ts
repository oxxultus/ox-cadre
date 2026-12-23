export const drivers = { codex: 'Codex', claude: 'Claude Code', gemini: 'Gemini CLI' } as const
export type Driver = keyof typeof drivers
export type Provider = string
export type Connection = {
  id: string
  kind: Driver
  name: string
  model: string
  efforts?: Record<string, string>
  enabled: boolean
}
export type ModelSelection = { provider: Provider; model: string; effort?: string | null }
export type LinkItem = { repo: string; kind: 'pull' | 'issue'; number: number; title: string }
export type Folder = { id: string; path: string }
export type ChatItem = {
  root: string
  links: LinkItem[]
  id: string
  project: string
  title: string
  status: string
  pinned: boolean
  archived: boolean
}
export type Profile = ModelSelection & {
  name: string
  instructions: string
  skills: string[]
  servers: string[]
}
export type Server = { name: string; command: string; args: string[] }
export type Project = {
  folders: Folder[]
  root?: string
  id: string
  name: string
  path: string
  base: Profile
  agents: Profile[]
  servers: Server[]
}
export type Workspace = { id: string; name: string; projects: string[]; panes: string[] }
export type Skill = { id: string; repo: string; sha: string; path: string; name: string }
export type Snapshot = {
  apiVersion: number
  repositories: Record<string, string>
  config: {
    rev: number
    providers: { primary: string; entries: Connection[] }
    workspaces: Workspace[]
    projects: Project[]
    skills: Skill[]
  }
  chats: ChatItem[]
  providers: Provider[]
}
export type Answer = ModelSelection & {
  name: string
  task: string
  status: string
  text: string
}
export type Turn = ModelSelection & {
  prompt: string
  answers: Answer[]
  summary: string
  status: string
}
export type Chat = { id: string; project: string; turns: Turn[] }
export type Appearance = { theme: 'system' | 'light' | 'dark'; icon: string }
type BrowserStatus = { key: string; url: string; error: string; loading: boolean }
declare global {
  interface Window {
    cadre: {
      upgradeService: () => Promise<void>
      appearance: (input?: Appearance) => Promise<Appearance>
      request: <T>(r: Record<string, unknown>) => Promise<T>
      pickRoot: (project: string) => Promise<string | null>
      pick: (workspace: string) => Promise<string | null>
      projectView: <T>(input: Record<string, unknown>) => Promise<T>
      browser: (r: Record<string, unknown>) => Promise<void>
      onBrowser: (fn: (v: BrowserStatus) => void) => () => void
    }
  }
}
export const rpc = window.cadre.request
export const message = (e: unknown) =>
  String(e).replace(/^.*?Error: (?:Error invoking remote method '[^']+': (?:Error: )?)?/, '')
export function toggle<T>(list: T[], v: T) {
  return list.includes(v) ? list.filter((t) => t !== v) : [...list, v]
}
export type Report = (e: unknown) => void
