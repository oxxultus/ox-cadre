import { createRoot } from 'react-dom/client'
import { useEffect, useRef, useState } from 'react'
import {
  FolderPlus,
  FolderOpen,
  BookOpen,
  PanelLeft,
  ChevronDown,
  Plus,
  Columns2,
  SquarePen,
  X,
  Settings2,
  LoaderCircle,
  Folder,
  MessageSquare,
  Check,
  Layers3,
  AlertCircle,
} from 'lucide-react'
import { Pane, Mark } from './chat'
import { Browser } from './panels'
import { Spaces, Settings, Skills } from './settings'
import { rpc, message, type Snapshot, type Workspace } from './api'
import './styles.css'
type Dialog = 'settings' | 'spaces' | 'skills' | ''
function App() {
  const [snapshot, set] = useState<Snapshot>()
  const [workspaceId, selectWS] = useState(localStorage.workspace || '')
  const [focus, activate] = useState('')
  const [threads, choose] = useState<Record<string, string | null>>({})
  const [modal, open] = useState<Dialog>('')
  const [expanded, expand] = useState(true)
  const [error, setError] = useState('')
  const [webId, browse] = useState('')
  const generation = useRef(0)
  function report(e: unknown) {
    setError(message(e))
  }
  async function refresh() {
    const ticket = ++generation.current
    const data = await rpc<Snapshot>({ op: 'overview' })
    if (ticket === generation.current) set(data)
    return data
  }
  useEffect(() => {
    const load = () => refresh().catch(report)
    load()
    window.addEventListener('focus', load)
    return () => window.removeEventListener('focus', load)
  }, [])
  useEffect(() => {
    const timer = setInterval(
      () => {
        if (!document.hidden) refresh().catch(report)
      },
      snapshot?.chats.some((c) => c.status === 'running') ? 1600 : 8000,
    )
    return () => clearInterval(timer)
  }, [snapshot?.chats.some((c) => c.status === 'running')])
  if (!snapshot)
    return (
      <div className="boot">
        <Mark />
        {error || 'Cadre 시작 중…'}
        {error && <button onClick={() => refresh().catch(report)}>다시 시도</button>}
      </div>
    )
  const data = snapshot
  const { config, chats } = data
  const w = config.workspaces.find((s) => s.id === workspaceId) || config.workspaces[0]
  const active = w.panes.includes(focus) ? focus : w.panes[0]
  const get = (id: string) => config.projects.find((p) => p.id === id)!
  const project = get(active)
  const thread = (id: string) =>
    threads[id] === undefined ? chats.find((c) => c.project === id)?.id || null : threads[id]
  const select = (pid: string, t: string | null) => choose((old) => ({ ...old, [pid]: t }))
  function switchSpace(id: string) {
    localStorage.workspace = id
    selectWS(id)
    activate('')
    browse('')
  }
  async function layout(panes: string[]) {
    const workspaces = config.workspaces.map((s: Workspace) =>
      s.id === w.id ? { ...s, panes } : s,
    )
    try {
      await rpc({ op: 'layout', workspaces, rev: config.rev })
      await refresh()
      if (!panes.includes(webId)) browse('')
    } catch (e) {
      report(e)
      await refresh()
    }
  }
  function show(id: string, split = false) {
    if (split) {
      if (w.panes.includes(id)) {
        if (w.panes.length > 1) layout(w.panes.filter((x) => x !== id))
      } else if (w.panes.length < 4) {
        layout([...w.panes, id])
        activate(id)
        browse('')
      } else report('한 화면에 최대 4개 프로젝트를 표시할 수 있어요.')
    } else {
      if (!w.panes.includes(id))
        layout(w.panes.length ? w.panes.map((x) => (x === active ? id : x)) : [id])
      activate(id)
    }
  }
  async function add() {
    try {
      const id = await window.cadre.pick(w.id)
      if (id) {
        await refresh()
        activate(id)
        browse('')
      }
    } catch (e) {
      report(e)
    }
  }
  const shared = { data, close: () => open(''), refresh }
  return (
    <div className={'shell' + (expanded ? '' : ' collapsed')}>
      <div className="titlebar">
        <div className="traffic" />
        <button title="사이드바" onClick={() => expand(!expanded)}>
          <PanelLeft />
        </button>
        <Mark />
        <strong>Cadre</strong>
        <div className="grow" />
        <span className="daemon">
          <i />
          cadred
        </span>
      </div>
      {expanded && (
        <aside>
          <div className="spacebar">
            <Layers3 />
            <select
              aria-label="작업공간"
              value={w.id}
              onChange={(e) => switchSpace(e.target.value)}
            >
              {config.workspaces.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.name}
                </option>
              ))}
            </select>
            <ChevronDown className="caret" />
            <button title="작업공간 편집" onClick={() => open('spaces')}>
              <Settings2 />
            </button>
          </div>
          {project && (
            <button className="new" onClick={() => select(active, null)}>
              <SquarePen />새 대화
            </button>
          )}
          <div className="caption">
            프로젝트 <span>{w.projects.length}</span>
            <div className="grow" />
            <button title="프로젝트 폴더 추가" onClick={add}>
              <Plus />
            </button>
          </div>
          <nav>
            {w.projects.map((id) => {
              const p = get(id),
                shown = w.panes.includes(id),
                list = chats.filter((c) => c.project === id)
              return (
                <div key={id} className="group">
                  <div className={'project' + (active === id ? ' current' : '')}>
                    <button className="pname" onClick={() => show(id)} title={p.path}>
                      {shown ? <FolderOpen /> : <Folder />}
                      <span className="truncate">{p.name}</span>
                      {list.some((c) => c.status === 'running') && (
                        <LoaderCircle className="spin" />
                      )}
                    </button>
                    <button
                      title={shown && w.panes.length > 1 ? '분할에서 빼기' : '나란히 열기'}
                      className={shown && w.panes.length > 1 ? 'accent' : 'quiet'}
                      onClick={() => show(id, true)}
                    >
                      <Columns2 />
                    </button>
                  </div>
                  {shown &&
                    list.map((c) => (
                      <button
                        key={c.id}
                        className={'history' + (c.id === thread(id) ? ' picked' : '')}
                        onClick={() => {
                          activate(id)
                          select(id, c.id)
                        }}
                      >
                        {c.status === 'running' ? (
                          <LoaderCircle className="spin" />
                        ) : c.status === 'error' ? (
                          <AlertCircle className="danger" />
                        ) : (
                          <MessageSquare />
                        )}
                        <span className="truncate">{c.title}</span>
                      </button>
                    ))}
                </div>
              )
            })}
            <button className="sideline" onClick={add}>
              <FolderPlus />
              폴더 추가
            </button>
          </nav>
          <footer>
            <button onClick={() => open('skills')}>
              <BookOpen />
              스킬 보관함
              <span className="grow" />
              <small>{config.skills.length}</small>
            </button>
            {project && (
              <button onClick={() => open('settings')}>
                <Settings2 />
                에이전트와 도구
              </button>
            )}
          </footer>
        </aside>
      )}
      <main>
        {w.panes.length ? (
          <div className={'grid n' + w.panes.length}>
            {w.panes.map((id) => (
              <Pane
                key={id}
                p={get(id)}
                active={id === active}
                thread={thread(id)}
                data={data}
                focus={() => activate(id)}
                select={(t) => select(id, t)}
                split={w.panes.length > 1}
                close={() => layout(w.panes.filter((x) => x !== id))}
                settings={() => {
                  activate(id)
                  open('settings')
                }}
                browser={() => browse(webId === id ? '' : id)}
                refresh={refresh}
                report={report}
              />
            ))}
          </div>
        ) : (
          <div className="welcome first">
            <Mark />
            <h1>Cadre</h1>
            <p>One workspace. Many agents.</p>
            <div className="welcomeActions">
              <button className="primary" onClick={add}>
                <FolderPlus />
                프로젝트 폴더 열기
              </button>
              {config.projects.length > 0 && (
                <button className="outline" onClick={() => open('spaces')}>
                  등록한 프로젝트 선택
                </button>
              )}
            </div>
            <div className="installed">
              {['codex', 'claude', 'gemini'].map((name) => (
                <span key={name}>
                  {data.providers.some((id) => id === name) ? <Check /> : <span>–</span>}
                  {name}
                </span>
              ))}
            </div>
          </div>
        )}
        {webId && w.panes.includes(webId) && (
          <Browser
            p={get(webId)}
            key={webId}
            hidden={!!modal || !!error}
            close={() => browse('')}
          />
        )}
      </main>
      {modal === 'spaces' && <Spaces {...shared} active={w} select={switchSpace} />}
      {modal === 'settings' && project && <Settings key={active} {...shared} project={project} />}
      {modal === 'skills' && <Skills {...shared} />}
      {error && (
        <div className="toast" role="alert">
          <AlertCircle />
          <span>{error}</span>
          <button aria-label="오류 닫기" onClick={() => setError('')}>
            <X />
          </button>
        </div>
      )}
    </div>
  )
}
createRoot(document.getElementById('root')!).render(<App />)
