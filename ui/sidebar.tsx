import { Skeleton } from './skeleton'
import { useEffect, useRef, useState, type ReactNode } from 'react'
import {
  AlertCircle,
  Archive,
  ArchiveRestore,
  ChevronDown,
  ChevronRight,
  Columns2,
  Ellipsis,
  Folder,
  FolderOpen,
  FolderPlus,
  Layers3,
  LoaderCircle,
  MessageSquare,
  Pencil,
  Pin,
  PinOff,
  Plus,
  Search,
  Settings,
  Settings2,
  SquarePen,
  X,
} from 'lucide-react'
import { rpc, message, type ChatItem, type Snapshot, type Workspace, type Report } from './api'
import './sidebar.css'

type Change = { title: string } | { pinned: boolean } | { archived: boolean }
type SidebarProps = {
  data: Snapshot
  space: Workspace
  active: string
  thread: (id: string) => string | null
  expanded: boolean
  toggle: () => void
  switchSpace: (id: string) => void
  show: (id: string, split?: boolean) => void
  select: (pid: string, chat: string | null) => void
  add: () => void
  settings: (page: 'providers' | 'spaces') => void
  refresh: () => Promise<unknown>
  report: Report
  searchOpen: boolean
  search: (v: boolean) => void
}

function Group({
  name,
  children,
  extra,
}: {
  name: string
  children: ReactNode
  extra?: ReactNode
}) {
  const key = 'sidebar.section.' + name
  const [open, toggle] = useState(() => localStorage.getItem(key) !== 'closed')
  return (
    <section className="sideGroup">
      <div className="sideHeading">
        <button
          aria-expanded={open}
          onClick={() => {
            localStorage.setItem(key, open ? 'closed' : 'open')
            toggle(!open)
          }}
        >
          {name}
          {open ? <ChevronDown /> : <ChevronRight />}
        </button>
        {extra}
      </div>
      {open && children}
    </section>
  )
}

function ChatRow({
  chat,
  project,
  selected,
  go,
  edit,
}: {
  chat: ChatItem
  project: string
  selected: boolean
  go: () => void
  edit: (v: Change) => Promise<void>
}) {
  const pop = useRef<HTMLDivElement>(null)
  const [renaming, rename] = useState(false)
  const [title, change] = useState('')
  const cancel = useRef(false)
  function save() {
    rename(false)
    if (!cancel.current && title.trim() && title.trim() !== chat.title)
      void edit({ title: title.trim() })
  }
  return (
    <div className={'chatRow' + (selected ? ' selectedChat' : '')}>
      {renaming ? (
        <input
          autoFocus
          aria-label="대화 제목"
          maxLength={120}
          value={title}
          onFocus={(e) => e.target.select()}
          onChange={(e) => change(e.target.value)}
          onBlur={save}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return
            if (e.key === 'Escape') cancel.current = true
            if (e.key === 'Enter' || e.key === 'Escape') e.currentTarget.blur()
          }}
        />
      ) : (
        <>
          <button
            className="history"
            title={project + ' · ' + chat.title}
            aria-current={selected ? 'page' : undefined}
            onClick={go}
          >
            {chat.status === 'running' ? (
              <LoaderCircle className="spin" />
            ) : chat.status === 'error' ? (
              <AlertCircle className="danger" />
            ) : chat.pinned ? (
              <Pin />
            ) : null}
            <span className="truncate">{chat.title}</span>
          </button>
          <button
            className="chatMore"
            aria-label={chat.title + ' 대화 메뉴'}
            aria-haspopup="menu"
            onClick={(e) => {
              const el = pop.current!
              const pos = e.currentTarget.getBoundingClientRect()
              el.style.left = Math.min(pos.left, window.innerWidth - 195) + 'px'
              el.style.top = Math.max(6, Math.min(pos.bottom + 3, window.innerHeight - 139)) + 'px'
              el.togglePopover()
              if (el.matches(':popover-open')) el.querySelector('button')?.focus()
            }}
          >
            <Ellipsis />
          </button>
          <div
            ref={pop}
            popover="auto"
            className="chatMenu"
            role="menu"
            onKeyDown={(e) => {
              if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                e.preventDefault()
                const items = [
                  ...e.currentTarget.querySelectorAll('button:not(:disabled)'),
                ] as HTMLButtonElement[]
                items[
                  (items.indexOf(document.activeElement as HTMLButtonElement) +
                    (e.key === 'ArrowDown' ? 1 : -1) +
                    items.length) %
                    items.length
                ]?.focus()
              }
            }}
          >
            <button
              role="menuitem"
              onClick={() => {
                pop.current?.hidePopover()
                void edit({ pinned: !chat.pinned })
              }}
            >
              {chat.pinned ? <PinOff /> : <Pin />}
              {chat.pinned ? '고정 해제' : '대화 고정'}
            </button>
            <button
              role="menuitem"
              onClick={() => {
                pop.current?.hidePopover()
                cancel.current = false
                change(chat.title)
                rename(true)
              }}
            >
              <Pencil />
              이름 변경
            </button>
            <button
              role="menuitem"
              disabled={chat.status === 'running'}
              onClick={() => {
                pop.current?.hidePopover()
                void edit({ archived: true })
              }}
            >
              <Archive />
              보관
            </button>
          </div>
        </>
      )}
    </div>
  )
}

function SearchDialog({
  active,
  projects,
  items,
  workspace,
  project,
  go,
  restore,
  close,
}: {
  active: string
  projects: string[]
  items: ChatItem[]
  workspace: string
  project: (id: string) => string
  go: (c: ChatItem) => void
  restore: (c: ChatItem) => Promise<void>
  close: () => void
}) {
  const ref = useRef<HTMLDialogElement>(null)
  const input = useRef<HTMLInputElement>(null)
  const [query, change] = useState('')
  const [archived, archive] = useState(false)
  const [matches, found] = useState<Set<string>>()
  const [error, fail] = useState('')
  const [cursor, point] = useState(0)
  const [projectId, selectProject] = useState(active || '')
  const search = query.trim()
  useEffect(() => {
    const el = ref.current!
    el.showModal()
    input.current?.focus()
    return () => el.close()
  }, [])
  useEffect(() => {
    if (!search) return
    let live = true
    const timer = setTimeout(
      () =>
        rpc<string[]>({ op: 'searchChats', query: search, workspace })
          .then((ids) => {
            if (live) found(new Set(ids))
          })
          .catch((e) => {
            if (live) fail(message(e))
          }),
      170,
    )
    return () => {
      live = false
      clearTimeout(timer)
    }
  }, [search, workspace])
  const results = items.filter(
    (c) =>
      (!projectId || c.project === projectId) &&
      c.archived === archived &&
      (!search || matches?.has(c.id)),
  )
  const selected = Math.min(cursor, results.length - 1)
  const pick = (c: ChatItem) => {
    if (archived) void restore(c).catch((e) => fail(message(e)))
    else go(c)
  }
  return (
    <dialog
      className="chatSearch"
      ref={ref}
      aria-label="대화 검색"
      onCancel={close}
      onClick={(e) => {
        if (e.target === e.currentTarget) close()
      }}
    >
      <div className="searchLine">
        <Search />
        <input
          ref={input}
          aria-label="대화 검색어"
          placeholder="제목과 대화 내용 검색"
          maxLength={180}
          value={query}
          onChange={(e) => {
            if (e.target.value.trim() !== search) {
              found(undefined)
              fail('')
              point(0)
            }
            change(e.target.value)
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing || !results.length) return
            if (e.key === 'Enter') pick(results[selected])
            if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
              e.preventDefault()
              const next =
                (selected + (e.key === 'ArrowUp' ? -1 : 1) + results.length) % results.length
              point(next)
              ref.current
                ?.querySelectorAll('.searchHit')
                [next]?.scrollIntoView({ block: 'nearest' })
            }
          }}
        />
        <button aria-label="검색 닫기" onClick={close}>
          <X />
        </button>
      </div>
      <div className="searchTabs">
        <select
          aria-label="검색할 프로젝트"
          value={projectId}
          onChange={(e) => {
            selectProject(e.target.value)
            point(0)
          }}
        >
          <option value="">그룹 전체</option>
          {projects.map((id) => (
            <option key={id} value={id}>
              {project(id)}
            </option>
          ))}
        </select>
        {['대화', '보관함'].map((name, i) => (
          <button
            key={name}
            aria-pressed={archived === !!i}
            onClick={() => {
              archive(!!i)
              point(0)
              input.current?.focus()
            }}
          >
            {name}
          </button>
        ))}
      </div>
      <div className="searchBody">
        {error ? (
          <div role="alert" className="error">
            {error}
          </div>
        ) : search && !matches ? (
          <Skeleton label="대화 검색 중" rows={5} />
        ) : !results.length ? (
          <p role="status">
            {search
              ? '일치하는 대화가 없습니다.'
              : archived
                ? '보관한 대화가 없습니다.'
                : '아직 대화가 없습니다.'}
          </p>
        ) : (
          results.map((c, i) => (
            <button
              className={'searchHit' + (selected === i ? ' highlighted' : '')}
              onMouseMove={() => {
                if (i !== cursor) point(i)
              }}
              key={c.id}
              onClick={() => pick(c)}
            >
              {archived ? <Archive /> : c.pinned ? <Pin /> : <MessageSquare />}
              <span className="truncate">{c.title}</span>
              <small className="truncate">{project(c.project)}</small>
              {archived && (
                <span className="restore">
                  <ArchiveRestore />
                  복원
                </span>
              )}
            </button>
          ))
        )}
      </div>
    </dialog>
  )
}

export function Sidebar({
  data,
  space,
  active,
  thread,
  expanded,
  toggle,
  switchSpace,
  show,
  select,
  add,
  settings,
  refresh,
  report,
  searchOpen,
  search,
}: SidebarProps) {
  const [folders, setFolders] = useState<string[]>([])
  const [limit, more] = useState(30)
  const projects = new Map(data.config.projects.map((p) => [p.id, p]))
  const scope = new Set(space.projects)
  const items = data.chats.filter((c) => scope.has(c.project))
  const visible = items.filter((c) => !c.archived)
  const byProject = new Map<string, ChatItem[]>()
  for (const chat of visible) {
    if (!byProject.has(chat.project)) byProject.set(chat.project, [])
    byProject.get(chat.project)!.push(chat)
  }
  const projectChats = byProject.get(active) || []
  const pinned = projectChats.filter((c) => c.pinned)
  const recent = projectChats.filter((c) => !c.pinned)
  const name = (id: string) => projects.get(id)!.name
  function newChat() {
    const id = active || space.projects[0]
    if (!id) return add()
    show(id)
    select(id, null)
    requestAnimationFrame(() =>
      document
        .querySelector<HTMLTextAreaElement>(
          '[data-pid="' + CSS.escape(id) + '"] .composer textarea',
        )
        ?.focus(),
    )
  }
  function go(c: ChatItem) {
    search(false)
    show(c.project)
    select(c.project, c.id)
  }
  async function edit(c: ChatItem, change: Change) {
    await rpc({ op: 'editChat', id: c.id, change })
    if ('archived' in change && change.archived && thread(c.project) === c.id)
      select(c.project, null)
    await refresh()
  }
  const row = (c: ChatItem) => (
    <ChatRow
      key={c.id}
      chat={c}
      project={name(c.project)}
      selected={active === c.project && thread(active) === c.id}
      go={() => go(c)}
      edit={(change) => edit(c, change).catch(report)}
    />
  )
  useEffect(() => {
    function key(e: KeyboardEvent) {
      if (
        !(e.metaKey || e.ctrlKey) ||
        e.altKey ||
        e.isComposing ||
        document.querySelector('dialog[open],.xterm:focus-within')
      )
        return
      const code = e.key.toLowerCase()
      if (!e.shiftKey && code === 'k') search(true)
      else if (e.shiftKey && code === 'o') newChat()
      else if (e.shiftKey && code === 's') toggle()
      else return
      e.preventDefault()
    }
    window.addEventListener('keydown', key)
    return () => window.removeEventListener('keydown', key)
  })
  const [width, resize] = useState(() =>
    Math.max(218, Math.min(385, Number(localStorage.sidebarWidth) || 260)),
  )
  function widthTo(n: number) {
    const size = Math.min(385, Math.max(218, n))
    resize(size)
    localStorage.sidebarWidth = String(size)
  }
  return (
    <aside className="sidebar" aria-label="사이드바" style={{ width: expanded ? width : 54 }}>
      {expanded ? (
        <div className="spacebar">
          <Layers3 />
          <select
            aria-label="프로젝트 그룹"
            value={space.id}
            onChange={(e) => switchSpace(e.target.value)}
          >
            {data.config.workspaces.map((w) => (
              <option key={w.id} value={w.id}>
                {w.name}
              </option>
            ))}
          </select>
          <ChevronDown className="caret" />
          <button title="프로젝트 그룹 편집" onClick={() => settings('spaces')}>
            <Settings2 />
          </button>
        </div>
      ) : (
        <button
          className="sideAction"
          aria-label="프로젝트 그룹 편집"
          title="프로젝트 그룹 편집"
          onClick={() => settings('spaces')}
        >
          <Layers3 />
        </button>
      )}
      <button
        className="sideAction new"
        title="새 대화 (⌘⇧O)"
        aria-label="새 대화"
        onClick={newChat}
      >
        <SquarePen />
        {expanded && (
          <>
            새 대화<kbd>⇧⌘O</kbd>
          </>
        )}
      </button>
      <button
        className="sideAction"
        title="대화 검색 (⌘K)"
        aria-label="대화 검색"
        onClick={() => search(true)}
      >
        <Search />
        {expanded && (
          <>
            대화 검색<kbd>⌘K</kbd>
          </>
        )}
      </button>
      {expanded ? (
        <nav aria-label="프로젝트와 대화">
          <Group
            name="프로젝트"
            extra={
              <button title="프로젝트 폴더 추가" onClick={add}>
                <Plus />
              </button>
            }
          >
            {space.projects.map((id) => {
              const p = projects.get(id)!,
                shown = space.panes.includes(id),
                split = shown && space.panes.length > 1
              const list = byProject.get(id) || [],
                opened = folders.includes(id)
              return (
                <div key={id}>
                  <div className={'project' + (id === active ? ' current' : '')}>
                    <button
                      className="folderToggle"
                      title={p.name + ' 대화 목록'}
                      aria-expanded={opened}
                      onClick={() =>
                        setFolders(opened ? folders.filter((i) => i !== id) : [...folders, id])
                      }
                      aria-label={p.name + ' 대화 목록'}
                    >
                      {opened ? <ChevronDown /> : shown ? <FolderOpen /> : <Folder />}
                    </button>
                    <button className="pname" title={p.path} onClick={() => show(id)}>
                      <span className="truncate">{p.name}</span>
                      {list.some((c) => c.status === 'running') && (
                        <LoaderCircle className="spin" />
                      )}
                    </button>
                    <button
                      title={split ? '분할에서 빼기' : '나란히 열기'}
                      className={split ? 'accent' : 'quiet'}
                      onClick={() => show(id, true)}
                    >
                      <Columns2 />
                    </button>
                  </div>
                  {opened && (
                    <div className="projectChats">
                      <button
                        className="projectNew"
                        onClick={() => {
                          show(id)
                          select(id, null)
                        }}
                      >
                        <Plus />새 대화
                      </button>
                      {list.sort((a, b) => Number(b.pinned) - Number(a.pinned)).map(row)}
                    </div>
                  )}
                </div>
              )
            })}
            {!space.projects.length && (
              <button className="sideAction" onClick={add}>
                <FolderPlus />
                폴더 추가
              </button>
            )}
          </Group>
          {active && !folders.includes(active) && (
            <>
              {pinned.length > 0 && <Group name="고정됨">{pinned.map(row)}</Group>}
              <Group name="최근 대화">
                {recent.slice(0, limit).map(row)}
                {recent.length > limit && (
                  <button className="sideAction" onClick={() => more(limit + 30)}>
                    더 보기
                  </button>
                )}
                {!recent.length && <small className="emptyChat">최근 대화가 없습니다.</small>}
              </Group>
            </>
          )}
        </nav>
      ) : (
        <>
          <button className="sideAction" title="프로젝트 폴더 추가" onClick={add}>
            <FolderPlus />
          </button>
          <button className="sideAction" title="프로젝트 목록" onClick={toggle}>
            <Folder />
          </button>
          <div className="grow" />
        </>
      )}
      <footer>
        <button
          className="sideAction"
          title="설정 (⌘,)"
          aria-label="설정"
          onClick={() => settings('providers')}
        >
          <Settings />
          {expanded && (
            <>
              설정<kbd>⌘,</kbd>
            </>
          )}
        </button>
      </footer>
      {expanded && (
        <div
          className="resizeSidebar"
          role="separator"
          tabIndex={0}
          aria-label="사이드바 너비"
          aria-orientation="vertical"
          aria-valuemin={218}
          aria-valuemax={385}
          aria-valuenow={width}
          onDoubleClick={() => widthTo(260)}
          onPointerDown={(e) => e.currentTarget.setPointerCapture(e.pointerId)}
          onPointerMove={(e) => {
            if (e.currentTarget.hasPointerCapture(e.pointerId)) widthTo(e.clientX)
          }}
          onKeyDown={(e) => {
            if (e.key === 'ArrowLeft') widthTo(width - 12)
            if (e.key === 'ArrowRight') widthTo(width + 12)
          }}
        />
      )}
      {searchOpen && (
        <SearchDialog
          active={active}
          projects={space.projects}
          items={items}
          workspace={space.id}
          project={name}
          go={go}
          close={() => search(false)}
          restore={(c) => edit(c, { archived: false })}
        />
      )}
    </aside>
  )
}
