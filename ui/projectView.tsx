import { useEffect, useState } from 'react'
import {
  ArrowUp,
  ChevronDown,
  File,
  FileDiff,
  Folder,
  GitBranch,
  Laptop,
  Play,
  Plus,
  RefreshCw,
  Trash2,
  X,
} from 'lucide-react'
import { message, type Project, type Report } from './api'
import { Skeleton } from './skeleton'
import type { Tool } from './docks'
import { modelName, effortName } from './models'

type View = {
  device?: string
  branch?: string
  upstream?: string
  base?: string
  added?: number
  removed?: number
  text?: string
  entries?: { name: string; directory: boolean }[]
  error?: string
}
type Script = { name: string; command: string }
type ViewTool = Exclude<Tool, 'browser' | 'terminal' | 'chat' | 'pulls' | 'links'>
const editors = ['Visual Studio Code', 'Cursor', 'Zed', 'Finder']
const display = (editor: string) => (editor === 'Visual Studio Code' ? 'VS Code' : editor)
function useView(project: string, op: 'info' | ViewTool, file = '') {
  const [view, set] = useState<View>()
  const [revision, bump] = useState(0)
  const [base, compare] = useState(localStorage.getItem('base.' + project) || 'upstream')
  useEffect(() => {
    if (op === 'agents') return
    let active = true
    set(undefined)
    window.cadre.projectView<View>({ project, op, file, base }).then(
      (data) => {
        if (active) set(data)
      },
      (error) => {
        if (active) set({ error: message(error) })
      },
    )
    return () => {
      active = false
    }
  }, [project, op, file, base, revision])
  return {
    view,
    refresh: () => bump((n) => n + 1),
    changeBase: (v: string) => {
      localStorage.setItem('base.' + project, v)
      compare(v)
    },
  }
}

function Scripts({ project, run }: { project: string; run: (command: string) => void }) {
  const key = 'scripts.' + project
  const [items, set] = useState<Script[]>(() => JSON.parse(localStorage.getItem(key) || '[]'))
  const [editing, edit] = useState(false)
  function save(next: Script[]) {
    localStorage.setItem(key, JSON.stringify(next))
    set(next)
  }
  return (
    <>
      {items.map((item, i) => (
        <div className="scriptRow" key={i}>
          <button title={item.command} onClick={() => run(item.command)}>
            <Play />
            <span className="truncate">{item.name}</span>
          </button>
          <button
            aria-label={item.name + ' 삭제'}
            onClick={() => save(items.filter((_, k) => k !== i))}
          >
            <Trash2 />
          </button>
        </div>
      ))}
      {!editing ? (
        <button onClick={() => edit(true)}>
          <Plus />
          프로젝트 스크립트 추가
        </button>
      ) : (
        <form
          className="scriptForm"
          onSubmit={(event) => {
            event.preventDefault()
            const data = new FormData(event.currentTarget)
            const name = String(data.get('name')).trim()
            const command = String(data.get('command')).trim()
            if (!name || !command) return
            save([...items, { name, command }])
            edit(false)
          }}
        >
          <input
            name="name"
            placeholder="스크립트 이름"
            aria-label="스크립트 이름"
            autoFocus
            required
            maxLength={64}
          />
          <input
            name="command"
            placeholder="명령어"
            aria-label="명령어"
            required
            maxLength={2000}
          />
          <div className="row">
            <span className="grow" />
            <button type="button" onClick={() => edit(false)}>
              취소
            </button>
            <button className="primary">추가</button>
          </div>
        </form>
      )}
    </>
  )
}

export function ProjectInfo({
  p,
  run,
  diff,
  report,
  close,
}: {
  p: Project
  run: (command: string) => void
  diff: () => void
  report: Report
  close: () => void
}) {
  const { view, refresh, changeBase } = useView(p.root ?? p.id, 'info')
  const [editor, choose] = useState(localStorage.editor || editors[0])
  const launch = (editor: string) =>
    window.cadre.projectView({ op: 'open', project: p.root ?? p.id, editor }).catch(report)
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !document.querySelector('dialog[open],.xterm:focus-within')) close()
    }
    window.addEventListener('keydown', key)
    return () => window.removeEventListener('keydown', key)
  }, [close])
  return (
    <section className="projectInfo" aria-label="프로젝트 정보">
      {!view ? (
        <Skeleton variant="card" label="프로젝트 정보 불러오는 중" rows={6} />
      ) : (
        <>
          <div className="infoRow">
            <Laptop />
            <span className="truncate">{view.device || '이 기기'}</span>
            <button title="프로젝트 정보 새로고침" onClick={refresh}>
              <RefreshCw />
            </button>
            <button title="프로젝트 정보 닫기" onClick={close}>
              <X />
            </button>
          </div>
          <button title={p.path} onClick={() => launch('Finder')}>
            <Folder />
            로컬 체크아웃
          </button>
          <div className="editorRow">
            <button onClick={() => launch(editor)}>
              <svg viewBox="0 0 24 24" aria-hidden="true" fill="#087cbe">
                <path
                  d="M17 2L7 11 3 8 1 10l4 3-4 4 2 2 4-4 10 8 6-3V5zm0 6v9l-6-4z"
                  fillRule="evenodd"
                />
              </svg>
              {display(editor)}에서 열기
            </button>
            <label>
              <ChevronDown />
              <select
                aria-label="편집기 선택"
                value={editor}
                onChange={(e) => {
                  choose(e.target.value)
                  localStorage.editor = e.target.value
                }}
              >
                {editors.map((v) => (
                  <option key={v} value={v}>
                    {display(v)}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <Scripts project={p.root ?? p.id} run={run} />
          <hr />
          {view.branch ? (
            <>
              <div className="infoRow" title={'현재 브랜치 · ' + view.branch}>
                <GitBranch />
                <span className="truncate">{view.branch}</span>
                {view.upstream && (
                  <label title="변경 사항 비교 기준">
                    <ChevronDown />
                    <select
                      aria-label="변경 사항 비교 기준"
                      value={view.base === 'HEAD' ? 'HEAD' : 'upstream'}
                      onChange={(e) => changeBase(e.target.value)}
                    >
                      <option value="upstream">{view.upstream}과 비교</option>
                      <option value="HEAD">HEAD와 비교</option>
                    </select>
                  </label>
                )}
              </div>
              <button title={'변경 사항 vs ' + view.base} onClick={diff}>
                <FileDiff />
                변경 사항
                <span className="truncate">vs {view.base}</span>
                {view.added !== undefined && (
                  <span className="diffCounts">
                    +{view.added.toLocaleString()} <span>−{view.removed?.toLocaleString()}</span>
                  </span>
                )}
              </button>
            </>
          ) : (
            !view.error && (
              <div className="infoRow">
                <GitBranch />
                Git 저장소 없음
              </div>
            )
          )}
          {view.error && <div className="error">{view.error}</div>}
        </>
      )}
    </section>
  )
}

export function ProjectView({
  p,
  tool,
  settings,
}: {
  p: Project
  tool: ViewTool
  settings: () => void
}) {
  const [file, select] = useState('')
  const { view, refresh } = useView(p.root ?? p.id, tool, file)
  if (tool === 'agents')
    return (
      <div className="projectView">
        <h3>프로젝트 에이전트</h3>
        {p.agents.map((a) => (
          <div className="agentLine" key={a.name}>
            <b>@{a.name}</b>
            <p>
              {[a.provider, modelName(a.provider, a.model), effortName(a.effort)]
                .filter(Boolean)
                .join(' · ')}
            </p>
            {a.instructions && <p>{a.instructions}</p>}
          </div>
        ))}
        <button className="outline" onClick={settings}>
          에이전트와 도구 설정
        </button>
      </div>
    )
  return (
    <div className="projectView">
      <div className="row">
        {file && (
          <button title="상위 폴더" onClick={() => select(file.split('/').slice(0, -1).join('/'))}>
            <ArrowUp />
          </button>
        )}
        <strong className="truncate" title={file || p.path}>
          {file || p.path.split('/').at(-1) || p.name}
        </strong>
        <span className="grow" />
        <button title="새로고침" onClick={refresh}>
          <RefreshCw />
        </button>
      </div>
      {!view ? (
        <Skeleton label="정보 불러오는 중" rows={6} />
      ) : view.error ? (
        <div className="error">{view.error}</div>
      ) : (
        <>
          {tool === 'device' && (
            <>
              <h3>
                <Laptop />
                {view.device}
              </h3>
              <p>{p.path}</p>
            </>
          )}
          {tool === 'files' &&
            view.entries?.map((e) => (
              <button
                className="fileRow"
                key={e.name}
                onClick={() => select([file, e.name].filter(Boolean).join('/'))}
              >
                {e.directory ? <Folder /> : <File />}
                <span className="truncate">{e.name}</span>
              </button>
            ))}
          {tool === 'files' && !view.entries?.length && !view.text && (
            <p>{view.entries ? '빈 폴더입니다.' : '빈 파일입니다.'}</p>
          )}
          {tool === 'changes' && (
            <p>
              {view.branch ? view.branch + ' · ' + view.base + '와 비교' : 'Git 저장소가 없습니다.'}
            </p>
          )}
          {tool === 'changes' && view.branch && !view.text && (
            <p>추적 중인 파일에 변경 사항이 없습니다.</p>
          )}
          {view.text && <pre>{view.text}</pre>}
        </>
      )}
    </div>
  )
}
