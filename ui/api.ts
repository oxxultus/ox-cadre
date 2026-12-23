export const providers = { codex: 'Codex', claude: 'Claude', gemini: 'Gemini' } as const
export type Provider = keyof typeof providers
export type Profile = {
  name: string
  provider: Provider
  model: string
  instructions: string
  skills: string[]
  servers: string[]
}
export type Server = { name: string; command: string; args: string[] }
export type Project = {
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
  config: { rev: number; workspaces: Workspace[]; projects: Project[]; skills: Skill[] }
  chats: { id: string; project: string; title: string; status: string }[]
  providers: Provider[]
}
export type Answer = {
  name: string
  task: string
  provider: Provider
  model: string
  status: string
  text: string
}
export type Turn = {
  prompt: string
  provider: Provider
  model: string
  answers: Answer[]
  summary: string
  status: string
}
export type Chat = { id: string; project: string; turns: Turn[] }
type BrowserStatus = { url: string; error: string; loading: boolean }
declare global {
  interface Window {
    cadre: {
      request: <T>(r: Record<string, unknown>) => Promise<T>
      pick: (workspace: string) => Promise<string | null>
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
