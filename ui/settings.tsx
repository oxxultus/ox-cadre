import { Skeleton } from './skeleton'
import { ModelField } from './models'
import { useState, type ReactNode } from 'react'
import {
  ArrowDown,
  ArrowUp,
  Check,
  Download,
  Folder,
  Plus,
  Trash2,
  X,
  ChevronRight,
  BookOpen,
  Plug,
  Bot,
  Settings2,
  Search,
  LoaderCircle,
} from 'lucide-react'
import {
  rpc,
  message,
  toggle,
  type Profile,
  type Project,
  type Skill,
  type Snapshot,
  type Workspace,
  type ModelSelection,
} from './api'

export function Modal({
  title,
  children,
  close,
}: {
  title: string
  children: ReactNode
  close: () => void
}) {
  return (
    <section className="settingsPage" aria-label={title}>
      <div className="dialogTitle">
        <h2>{title}</h2>
        <button aria-label="닫기" onClick={close}>
          <X />
        </button>
      </div>
      {children}
    </section>
  )
}
function Failure({ error }: { error: string }) {
  return error ? (
    <div className="error" role="alert">
      {error}
    </div>
  ) : null
}
export type Common = { data: Snapshot; close: () => void; refresh: () => Promise<unknown> }
export function Spaces({
  data,
  active,
  select,
  close,
  refresh,
}: Common & { active: Workspace; select: (id: string) => void }) {
  const [original] = useState(data.config.workspaces)
  const [spaces, setSpaces] = useState(original)
  const [selected, choose] = useState(active.id)
  const w = spaces.find((v) => v.id === selected)!
  const [error, fail] = useState('')
  const [rev] = useState(data.config.rev)
  const edit = (delta: Partial<Workspace>) =>
    setSpaces(spaces.map((s) => (s === w ? { ...w, ...delta } : s)))
  function add() {
    const id = crypto.randomUUID()
    setSpaces([
      ...spaces,
      { id, name: '프로젝트 그룹 ' + (spaces.length + 1), projects: [], panes: [] },
    ])
    choose(id)
  }
  const reorder = (i: number, j: number) => {
    const ids = w.projects.slice()
    ids.splice(j, 0, ...ids.splice(i, 1))
    edit({ projects: ids, panes: ids.filter((p) => w.panes.includes(p)) })
  }
  async function save() {
    try {
      await rpc({ op: 'layout', workspaces: spaces, rev })
      await refresh()
      select(w.id)
      close()
    } catch (e) {
      fail(message(e))
    }
  }
  return (
    <Modal title="프로젝트 그룹 편집" close={close}>
      <div className="dialogBody" data-unsaved={spaces !== original}>
        <div className="row">
          <select value={w.id} onChange={(e) => choose(e.target.value)}>
            {spaces.map((x) => (
              <option key={x.id} value={x.id}>
                {x.name}
              </option>
            ))}
          </select>
          <button className="outline" onClick={add}>
            <Plus />새 프로젝트 그룹
          </button>
        </div>
        <label>
          이름
          <input value={w.name} onChange={(e) => edit({ name: e.target.value })} />
        </label>
        <p className="hint">
          표시할 프로젝트를 선택하세요. 목록에서 빼도 파일과 대화는 유지됩니다.
        </p>
        {[
          ...w.projects,
          ...data.config.projects.map((p) => p.id).filter((id) => !w.projects.includes(id)),
        ].map((id, i) => {
          const p = data.config.projects.find((p) => p.id === id)!
          const included = w.projects.includes(id)
          return (
            <div className="item" key={id}>
              <label className="flex">
                <input
                  type="checkbox"
                  checked={included}
                  onChange={() => {
                    const projects = toggle(w.projects, id)
                    const panes = w.panes.filter((v) => projects.includes(v))
                    edit({ projects, panes: panes.length ? panes : projects.slice(0, 1) })
                  }}
                />
                <Folder />
                {p.name}
                <small className="truncate" title={p.path}>
                  {p.path}
                </small>
              </label>
              {included && (
                <>
                  <button aria-label="위로" disabled={!i} onClick={() => reorder(i, i - 1)}>
                    <ArrowUp />
                  </button>
                  <button
                    aria-label="아래로"
                    disabled={i === w.projects.length - 1}
                    onClick={() => reorder(i, i + 1)}
                  >
                    <ArrowDown />
                  </button>
                </>
              )}
            </div>
          )
        })}
        {spaces.length > 1 && (
          <button
            className="danger"
            onClick={() => {
              const next = spaces.filter((v) => v !== w)
              setSpaces(next)
              choose(next[0].id)
            }}
          >
            <Trash2 />
            프로젝트 그룹만 삭제
          </button>
        )}
        <Failure error={error} />
      </div>
      <div className="footer">
        <button onClick={close}>취소</button>
        <button className="primary" onClick={save}>
          저장
        </button>
      </div>
    </Modal>
  )
}
export function Model({
  value,
  update,
  data,
  finish,
}: {
  finish?: () => void
  value: ModelSelection
  update: (v: ModelSelection) => void
  data: Snapshot
}) {
  const entries = data.config.providers.entries
  const current = entries.find((p) => p.id === value.provider)!
  return (
    <div className="modelrow">
      <select
        aria-label="제공자"
        value={value.provider}
        onChange={(e) => {
          update({ provider: e.target.value, model: '', effort: null })
        }}
      >
        {entries
          .filter((p) => p.enabled || p.id === value.provider)
          .map((p) => (
            <option value={p.id} key={p.id} disabled={!p.enabled}>
              {p.name}
              {!p.enabled ? ' · 꺼짐' : data.providers.includes(p.id) ? '' : ' · 미설치'}
            </option>
          ))}
      </select>
      <ModelField
        key={current.id}
        connection={current}
        value={value.model}
        change={(model) =>
          update({
            provider: value.provider,
            model,
            effort: model === value.model ? value.effort : null,
          })
        }
        effort={value.effort}
        changeEffort={
          finish
            ? undefined
            : (effort) =>
                update({ provider: value.provider, model: value.model || current.model, effort })
        }
        finish={finish}
      />
    </div>
  )
}
export function Settings({ data, project, close, refresh }: Common & { project: Project }) {
  const [rev] = useState(data.config.rev)
  const [original] = useState(project)
  const [p, set] = useState(original)
  const [index, choose] = useState(-1)
  const [error, fail] = useState('')
  const [mcp, setMcp] = useState(JSON.stringify(p.servers, null, 2))
  const profile = index === -1 ? p.base : p.agents[index]
  function update(values: Partial<Profile>) {
    const next = { ...profile, ...values }
    set(
      index === -1
        ? { ...p, base: next }
        : { ...p, agents: p.agents.map((a, i) => (i === index ? next : a)) },
    )
  }
  function add(name = '', instructions = '') {
    choose(p.agents.length)
    set({ ...p, agents: [...p.agents, { ...p.base, name, instructions, servers: [], skills: [] }] })
  }
  function applyServers() {
    const servers = JSON.parse(mcp)
    if (
      !Array.isArray(servers) ||
      servers.some(
        (s) =>
          !s ||
          typeof s.name !== 'string' ||
          typeof s.command !== 'string' ||
          !Array.isArray(s.args) ||
          s.args.some((a: unknown) => typeof a !== 'string'),
      )
    )
      throw Error('MCP 설정은 name, command, args가 있는 배열이어야 합니다.')
    const trim = (a: Profile) => ({
      ...a,
      servers: a.servers.filter((name) => servers.some((s) => s.name === name)),
    })
    const next = { ...p, servers, base: trim(p.base), agents: p.agents.map(trim) }
    set(next)
    fail('')
    return next
  }
  async function save() {
    try {
      const next = applyServers()
      if (
        [next.base, ...next.agents].some(
          (a) =>
            data.config.providers.entries.find((p) => p.id === a.provider)?.kind === 'gemini' &&
            a.servers.length,
        )
      )
        throw Error('Gemini의 개별 MCP 지정은 아직 지원하지 않습니다.')
      await rpc({
        op: 'configure',
        project: p.id,
        rev,
        base: next.base,
        agents: next.agents,
        servers: next.servers,
      })
      await refresh()
      close()
    } catch (e) {
      fail(message(e))
    }
  }
  return (
    <Modal title={p.name + ' · 에이전트와 도구'} close={close}>
      <div
        className="dialogBody"
        data-unsaved={p !== original || mcp !== JSON.stringify(original.servers, null, 2)}
      >
        <div className="tabs">
          <button className={index < 0 ? 'selected' : ''} onClick={() => choose(-1)}>
            <Settings2 />
            기본 채팅
          </button>
          {p.agents.map((a, i) => (
            <button className={index === i ? 'selected' : ''} key={i} onClick={() => choose(i)}>
              @{a.name || '새 역할'}
            </button>
          ))}
          <button onClick={() => add()}>
            <Plus />
            에이전트
          </button>
        </div>
        {!p.agents.length && (
          <button
            className="sample"
            onClick={() => {
              set({
                ...p,
                agents: [
                  {
                    ...p.base,
                    name: 'Architect',
                    instructions: '구조와 의존성을 중심으로 분석하세요.',
                    skills: [],
                    servers: [],
                  },
                  {
                    ...p.base,
                    name: 'Reviewer',
                    instructions: '오류 가능성과 누락된 테스트를 검토하세요.',
                    skills: [],
                    servers: [],
                  },
                ],
              })
              choose(0)
            }}
          >
            <Bot />
            분석·리뷰 에이전트 2개 만들기
            <ChevronRight />
          </button>
        )}
        {index >= 0 && (
          <div className="row">
            <input
              aria-label="에이전트 이름"
              placeholder="에이전트 이름 (공백 없이)"
              value={profile.name}
              onChange={(e) => update({ name: e.target.value })}
            />
            <button
              className="danger"
              onClick={() => {
                set({ ...p, agents: p.agents.filter((_, i) => i !== index) })
                choose(-1)
              }}
            >
              <Trash2 />
              삭제
            </button>
          </div>
        )}
        <Model key={index} value={profile} update={update} data={data} />
        <label>
          지침
          <textarea
            value={profile.instructions}
            onChange={(e) => update({ instructions: e.target.value })}
            rows={3}
            placeholder="이 역할이 집중할 작업과 응답 방식을 입력하세요."
          />
        </label>
        <h3>
          <BookOpen />
          사용할 스킬
        </h3>
        {!data.config.skills.length && <small>사이드바의 스킬 보관함에서 먼저 가져오세요.</small>}
        {data.config.skills.map((s) => (
          <label className="item" key={s.id}>
            <input
              type="checkbox"
              checked={profile.skills.includes(s.id)}
              onChange={() => update({ skills: toggle(profile.skills, s.id) })}
            />
            {s.name}
            <small>
              {s.repo} · {s.sha.slice(0, 7)}
            </small>
          </label>
        ))}
        <h3>
          <Plug />
          MCP 서버
        </h3>
        {p.servers.map((s) => (
          <label className="item" key={s.name}>
            <input
              type="checkbox"
              checked={profile.servers.includes(s.name)}
              onChange={() => update({ servers: toggle(profile.servers, s.name) })}
            />
            {s.name}
            <small>{s.command}</small>
          </label>
        ))}
        <details>
          <summary>프로젝트의 로컬 서버 편집</summary>
          <p className="hint">
            신뢰하는 실행 파일만 등록하세요. 선택한 서버는 해당 역할 실행 시 로컬 권한으로 시작될 수
            있습니다. 비밀 키는 여기에 저장하지 마세요.
          </p>
          <code>[&#123;"name":"design","command":"/절대경로/서버","args":[]&#125;]</code>
          <textarea
            aria-label="MCP JSON"
            rows={4}
            value={mcp}
            onChange={(e) => setMcp(e.target.value)}
          />
          <button
            className="outline"
            onClick={() => {
              try {
                applyServers()
              } catch (e) {
                fail(message(e))
              }
            }}
          >
            목록에 반영
          </button>
        </details>
      </div>
      <div className="footer">
        <Failure error={error} />
        <small className="grow">각 역할에 체크한 항목만 다음 요청부터 적용합니다.</small>
        <button onClick={close}>취소</button>
        <button className="primary" onClick={save}>
          저장
        </button>
      </div>
    </Modal>
  )
}
type Discovery = { repo: string; sha: string; paths: string[] }
export function Skills({ data, close, refresh }: Common) {
  const [input, change] = useState('')
  const [result, found] = useState<Discovery>()
  const [error, fail] = useState('')
  const [busy, wait] = useState(false)
  const [view, show] = useState('')
  async function run(fn: () => Promise<void>) {
    wait(true)
    fail('')
    try {
      await fn()
    } catch (e) {
      fail(message(e))
    } finally {
      wait(false)
    }
  }
  function discover(repo: string) {
    change(repo)
    found(undefined)
    show('')
    run(async () => found(await rpc<Discovery>({ op: 'discover', repo })))
  }
  function read(s: Skill) {
    run(async () => show(await rpc<string>({ op: 'skill', id: s.id })))
  }
  return (
    <Modal title="스킬 보관함" close={close}>
      <div className="dialogBody">
        <form
          className="row"
          onSubmit={(e) => {
            e.preventDefault()
            discover(input)
          }}
        >
          <input
            aria-label="GitHub 저장소"
            placeholder="GitHub 공개 저장소 주소 또는 owner/repo"
            value={input}
            onChange={(e) => change(e.target.value)}
          />
          <button className="primary" disabled={busy || !input.trim()}>
            {busy ? <LoaderCircle className="spin" /> : <Search />}검색
          </button>
        </form>
        <div className="tabs">
          {['anthropics/skills', 'vercel-labs/agent-skills'].map((s) => (
            <button key={s} disabled={busy} className="outline" onClick={() => discover(s)}>
              {s}
            </button>
          ))}
        </div>
        <p className="hint">
          커밋별 SKILL.md만 보관합니다. 스크립트와 부속 자료는 내려받지 않습니다. 내용을 검토한 뒤
          프로젝트 설정에서 역할별로 켜세요.
        </p>
        <Failure error={error} />
        {busy && !result && <Skeleton label="스킬 검색 중" rows={4} />}
        {result && (
          <>
            <h3>
              {result.repo} · {result.sha.slice(0, 7)}
            </h3>
            <div className="results">
              {!result.paths.length && <small>SKILL.md를 찾지 못했습니다.</small>}
              {result.paths.map((path) => {
                const saved = data.config.skills.some(
                  (s) => s.path === path && s.repo === result.repo && s.sha === result.sha,
                )
                return (
                  <div className="item" key={path}>
                    <span className="grow truncate" title={path}>
                      {path}
                    </span>
                    <button
                      disabled={saved || busy}
                      onClick={() =>
                        run(async () => {
                          await rpc({ op: 'install', repo: result.repo, sha: result.sha, path })
                          await refresh()
                        })
                      }
                    >
                      {saved ? <Check /> : <Download />}
                      {saved ? '추가됨' : '가져오기'}
                    </button>
                  </div>
                )
              })}
            </div>
          </>
        )}
        <h3>저장된 스킬 · {data.config.skills.length}</h3>
        {data.config.skills.map((s) => (
          <button className="item" key={s.id} onClick={() => read(s)}>
            <BookOpen />
            {s.name}
            <small>
              {s.repo} · {s.sha.slice(0, 7)}
            </small>
          </button>
        ))}
        {view && <pre className="results">{view}</pre>}
      </div>
      <div className="footer">
        <button onClick={close}>닫기</button>
      </div>
    </Modal>
  )
}
