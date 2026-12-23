import '@fontsource-variable/inter/wght.css'
import 'pretendard/dist/web/variable/pretendardvariable.css'
import { ProjectInfo } from './projectView'
import { Navigation } from './navigation'
import { Skeleton } from './skeleton'
import { createRoot } from 'react-dom/client'
import { useEffect, useRef, useState } from 'react'
import { WorkspaceDialog, sameLink, type LinkControls } from './repository'
import {
  FolderOpen,
  Link2,
  FolderPlus,
  Cable,
  X,
  AlertCircle,
  Brain,
  SquareMenu,
} from 'lucide-react'
import { Sidebar } from './sidebar'
import { Pane } from './chat'
import { IconContext, Mark, AppearanceSettings } from './appearance'
import type { Appearance, Project, LinkItem } from './api'
import { BottomDock, RightDock, DockButtons } from './dock'
import { useDocks } from './docks'
import { Spaces, Settings, Skills } from './settings'
import { rpc, message, type Snapshot, type Workspace } from './api'
import './styles.css'
import { Preferences, ProviderSettings, type Page } from './preferences'
type Dialog = Page | ''
function App() {
  const [appearance, setAppearance] = useState<Appearance>({ theme: 'system', icon: 'stack-D1' })
  const [snapshot, set] = useState<Snapshot>()
  const [workspaceId, selectWS] = useState(localStorage.workspace || '')
  const [focus, activate] = useState('')
  const [threads, choose] = useState<Record<string, string | null>>({})
  const [drafts, updateDrafts] = useState<Record<string, { root?: string; links?: LinkItem[] }>>({})
  const [workspaceOpen, manage] = useState(false)
  const insert = useRef<((text: string) => void) | null>(null)
  const [modal, open] = useState<Dialog>('')
  const [expanded, expand] = useState(localStorage.sidebar !== 'collapsed')
  const [searchOpen, search] = useState(false)
  function toggleSidebar() {
    localStorage.sidebar = expanded ? 'collapsed' : 'expanded'
    expand(!expanded)
  }
  const [error, setError] = useState('')
  const docks = useDocks(report)
  const [info, showInfo] = useState(false)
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
    window.cadre.appearance().then(setAppearance).catch(report)
    const load = () => refresh().catch(report)
    load()
    const shortcut = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === ',' && !document.querySelector('dialog[open]')) {
        e.preventDefault()
        open((old) => old || 'providers')
      }
    }
    window.addEventListener('keydown', shortcut)
    window.addEventListener('focus', load)
    return () => {
      window.removeEventListener('focus', load)
      window.removeEventListener('keydown', shortcut)
    }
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
        {error || <Skeleton label="Cadre 시작 중" rows={3} />}
        {error && <button onClick={() => refresh().catch(report)}>다시 시도</button>}
      </div>
    )
  const data = snapshot
  const { config, chats } = data
  if ((snapshot.apiVersion ?? 0) < 5)
    return (
      <div className="boot">
        <Mark />
        <h2>Cadre 서비스 업데이트</h2>
        <p>이전 서비스가 실행 중입니다. 다시 시작하면 열려 있는 터미널이 종료됩니다.</p>
        {error && <div className="error">{error}</div>}
        {chats.some((c) => c.status === 'running') && (
          <small>진행 중인 작업이 끝나면 다시 시작할 수 있습니다.</small>
        )}
        <button
          className="primary"
          disabled={chats.some((c) => c.status === 'running')}
          onClick={() => window.cadre.upgradeService().then(refresh).catch(report)}
        >
          서비스 다시 시작
        </button>
      </div>
    )
  const w = config.workspaces.find((s) => s.id === workspaceId) || config.workspaces[0]
  const active = w.panes.includes(focus) ? focus : w.panes[0]
  const thread = (id: string) =>
    threads[id] === undefined
      ? chats.find((c) => c.project === id && !c.archived)?.id || null
      : threads[id]
  const bound = new Map<string, Project>()
  for (const p of config.projects) {
    for (const folder of [p, ...p.folders])
      bound.set(folder.id, { ...p, root: folder.id, path: folder.path })
  }
  const current = (id: string) => {
    const chatId = thread(id)
    return chats.find((c) => c.project === id && c.id === chatId)
  }
  const rootFor = (id: string) => current(id)?.root || drafts[id]?.root || id
  const get = (id: string) => bound.get(rootFor(id))!
  const root = rootFor(active)
  const selected = current(active)
  const project = get(active)
  const right = docks.group(root, 'right')
  const linkControls: LinkControls = {
    chat: selected,
    links: selected?.links ?? drafts[active]?.links ?? [],
    workspace: () => manage(true),
    changeLink: async (item, remove) => {
      if (!remove && linkControls.links.length >= 100)
        throw Error('대화당 최대 100개까지 연결할 수 있습니다.')
      const ref: LinkItem = {
        repo: item.repo,
        kind: item.kind,
        number: item.number,
        title: item.title,
      }
      if (selected) {
        await rpc({
          op: 'editChat',
          id: selected.id,
          change: remove ? { unlink: ref } : { link: ref },
        })
        await refresh()
      } else {
        updateDrafts((old) => {
          const links = (old[active]?.links ?? []).filter((x) => !sameLink(x, ref))
          if (!remove) links.unshift(ref)
          return { ...old, [active]: { ...old[active], links } }
        })
      }
    },
    insert: (text) => insert.current?.(text),
  }
  const select = (pid: string, t: string | null) => choose((old) => ({ ...old, [pid]: t }))
  function switchSpace(id: string) {
    localStorage.workspace = id
    selectWS(id)
    activate('')
  }
  async function layout(panes: string[]) {
    const workspaces = config.workspaces.map((s: Workspace) =>
      s.id === w.id ? { ...s, panes } : s,
    )
    try {
      await rpc({ op: 'layout', workspaces, rev: config.rev })
      await refresh()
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
      }
    } catch (e) {
      report(e)
    }
  }
  const bottom = docks.group(root, 'bottom')
  const currentThread = active ? thread(active) : null
  const title = chats.find((c) => c.id === currentThread)?.title || '새 대화'
  const shared = { data, close: () => open(''), refresh }
  return (
    <IconContext.Provider value={appearance.icon}>
      <div className={'shell' + (expanded ? '' : ' collapsed')}>
        <Navigation
          key={w.id}
          expanded={expanded}
          toggle={toggleSidebar}
          appearance={() => open('appearance')}
          project={active}
          thread={currentThread}
          data={data}
          space={w}
          go={(id, t) => {
            show(id)
            select(id, t)
          }}
        />
        <Sidebar
          data={data}
          space={w}
          active={active}
          thread={thread}
          switchSpace={switchSpace}
          show={show}
          select={select}
          add={add}
          expanded={expanded}
          toggle={toggleSidebar}
          refresh={refresh}
          report={report}
          settings={open}
          searchOpen={searchOpen}
          search={search}
        />
        <main className={right.open ? (right.large ? 'withDock dockOnly' : 'withDock') : ''}>
          <div className="centerSpace">
            <div className="headingBar">
              {project && (
                <>
                  <button
                    title="프로젝트 설정"
                    className="projectCrumb"
                    onClick={() => open('settings')}
                  >
                    <Brain />
                    <span className="truncate">
                      [{w.name}] {project.name}
                    </span>
                  </button>
                  <span className="slash">/</span>
                  <span className="threadCrumb truncate" title={title}>
                    {title}
                  </span>
                  <div className="grow" />
                  <button
                    className="folderSwitch"
                    aria-label="작업공간 설정"
                    title={project.path}
                    onClick={linkControls.workspace}
                  >
                    <FolderOpen />
                    <span className="truncate">{project.path.split('/').at(-1) || '/'}</span>
                  </button>
                  {!!linkControls.links.length && (
                    <button
                      title="연결된 항목"
                      className="linkCount"
                      onClick={() => {
                        const tab = right.tabs.find((t) => t.tool === 'links')
                        if (tab) right.pick(tab.id)
                        else right.add('links')
                      }}
                    >
                      <Link2 />
                      {linkControls.links.length}
                    </button>
                  )}
                  <button
                    className="infoToggle"
                    title="프로젝트 정보"
                    aria-pressed={info}
                    onClick={() => showInfo(!info)}
                  >
                    <SquareMenu />
                  </button>
                  {!right.open && <DockButtons right={right} bottom={bottom} />}
                </>
              )}
            </div>
            <div className="workspaceBody">
              {w.panes.length ? (
                <div className={'grid n' + w.panes.length}>
                  {w.panes.map((id) => {
                    const bottom = docks.group(rootFor(id), 'bottom')
                    return (
                      <Pane
                        key={id}
                        p={get(id)}
                        active={id === active}
                        thread={thread(id)}
                        insertRef={id === active ? insert : undefined}
                        newLinks={drafts[id]?.links}
                        onStarted={() =>
                          updateDrafts((old) => {
                            const next = { ...old }
                            delete next[id]
                            return next
                          })
                        }
                        data={data}
                        focus={() => activate(id)}
                        select={(t) => select(id, t)}
                        split={w.panes.length > 1}
                        close={() => layout(w.panes.filter((x) => x !== id))}
                        connections={() => open('providers')}
                        settings={() => {
                          activate(id)
                          open('settings')
                        }}
                        browser={docks.group(rootFor(id), 'right').browser}
                        terminal={bottom.toggle}
                        bottom={bottom.open && <BottomDock group={bottom} p={get(id)} />}
                        refresh={refresh}
                        report={report}
                      />
                    )
                  })}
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
                  <button className="installed" onClick={() => open('providers')}>
                    <Cable />
                    프로바이더 연결
                  </button>
                </div>
              )}
              {info && project && (
                <ProjectInfo
                  key={root}
                  p={project}
                  close={() => showInfo(false)}
                  run={bottom.run}
                  diff={() => {
                    showInfo(false)
                    right.add('changes')
                  }}
                  report={report}
                />
              )}
            </div>
          </div>
          {docks.projects.map((id) => {
            const group = docks.group(id, 'right')
            const p = bound.get(id)
            if (!p) return null
            return (
              <RightDock
                controls={<DockButtons right={group} bottom={docks.group(id, 'bottom')} />}
                key={id}
                group={group}
                p={p}
                active={root === id}
                linkControls={linkControls}
                startSideChat={() => select(p.id, thread(p.id))}
                obscured={!!modal || !!error || searchOpen || workspaceOpen}
                data={data}
                report={report}
                refresh={refresh}
                connections={() => open('providers')}
                settings={() => open('settings')}
              />
            )
          })}
        </main>
        {workspaceOpen && project && (
          <WorkspaceDialog
            key={selected?.id || active}
            p={bound.get(active)!}
            chat={selected}
            root={root}
            repositories={data.repositories}
            save={async (id, repo) => {
              if ((selected && id !== root) || repo !== undefined) {
                await rpc({
                  op: 'setWorkspace',
                  project: active,
                  chat: id !== root ? selected?.id : undefined,
                  root: id,
                  repo,
                })
                await refresh()
              }
              if (!selected)
                updateDrafts((old) => ({ ...old, [active]: { ...old[active], root: id } }))
            }}
            refresh={refresh}
            close={() => manage(false)}
          />
        )}
        {modal && (
          <Preferences page={modal} change={open} project={project} close={shared.close}>
            {modal === 'providers' && <ProviderSettings {...shared} />}
            {modal === 'spaces' && <Spaces {...shared} active={w} select={switchSpace} />}
            {modal === 'settings' && project && (
              <Settings key={active} {...shared} project={project} />
            )}
            {modal === 'appearance' && (
              <AppearanceSettings
                value={appearance}
                update={setAppearance}
                close={() => open('')}
              />
            )}
            {modal === 'skills' && <Skills {...shared} />}
          </Preferences>
        )}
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
    </IconContext.Provider>
  )
}
createRoot(document.getElementById('root')!).render(<App />)
