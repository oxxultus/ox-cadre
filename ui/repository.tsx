import { useEffect, useRef, useState } from 'react'
import {
  ArrowLeft,
  ArrowUpRight,
  Check,
  CircleDot,
  Folder,
  FolderPlus,
  GitBranch,
  GitPullRequest,
  GitPullRequestDraft,
  Link2,
  Plus,
  RefreshCw,
  Search,
  Unlink,
  X,
  MessageSquarePlus,
} from 'lucide-react'
import { message, type Project, type LinkItem, type ChatItem } from './api'
import { Skeleton } from './skeleton'
import './repository.css'

type Repo = { repo: string; remote: string; branch: string }
type Item = LinkItem & {
  state: string
  author: string
  updatedAt: string
  draft?: boolean
  review?: string
  base?: string
  head?: string
  added?: number
  removed?: number
  mergeable?: string
  body?: string
  labels?: string[]
  checks?: { name: string; state: string }[]
  fileCount?: number
  files?: { path: string; additions: number; deletions: number }[]
}
const states: Record<string, string> = {
  OPEN: '열림',
  CLOSED: '닫힘',
  MERGED: '병합됨',
  APPROVED: '승인',
  CHANGES_REQUESTED: '변경 요청',
  REVIEW_REQUIRED: '리뷰 필요',
  CONFLICTING: '충돌',
}
const view = window.cadre.projectView
function url(t: LinkItem) {
  return (
    'https://github.com/' + t.repo + '/' + (t.kind === 'pull' ? 'pull' : 'issues') + '/' + t.number
  )
}
export function sameLink(a: LinkItem, b: LinkItem) {
  return a.repo.toLowerCase() === b.repo.toLowerCase() && a.kind === b.kind && a.number === b.number
}
function useRepo(project?: string, revision = 0): { info?: Repo; error?: string } {
  const [result, set] = useState<{
    project: string
    revision: number
    info?: Repo
    error?: string
  }>()
  useEffect(() => {
    if (!project) return
    let live = true
    view<Repo>({ project, op: 'repo' }).then(
      (info) => {
        if (live) set({ project, revision, info })
      },
      (e) => {
        if (live) set({ project, revision, error: message(e) })
      },
    )
    return () => {
      live = false
    }
  }, [project, revision])
  return result && result.project === project && result.revision === revision ? result : {}
}

export function WorkspaceDialog({
  p,
  chat,
  root,
  repositories,
  save,
  refresh,
  close,
}: {
  p: Project
  chat?: ChatItem
  root: string
  repositories: Record<string, string>
  save: (id: string, repo?: string) => Promise<void>
  refresh: () => Promise<unknown>
  close: () => void
}) {
  const dialog = useRef<HTMLDialogElement>(null)
  const [selected, choose] = useState(root)
  const [edit, set] = useState<Record<string, string>>({})
  const [pending, busy] = useState(false)
  const [error, fail] = useState('')
  const { info, error: repoError } = useRepo(selected)
  const folders = [p, ...p.folders]
  const stored = repositories[selected] || ''
  const custom = edit[selected] ?? stored
  const running = chat?.status === 'running'
  useEffect(() => {
    const el = dialog.current!
    el.showModal()
    return () => el.close()
  }, [])
  async function add() {
    try {
      const id = await window.cadre.pickRoot(p.id)
      if (id) {
        await refresh()
        choose(id)
      }
    } catch (e) {
      fail(message(e))
    }
  }
  async function submit() {
    busy(true)
    try {
      const repo = custom
        .trim()
        .replace(/^https:\/\/github\.com\//i, '')
        .replace(/\/$/, '')
        .replace(/\.git$/i, '')
      if (custom.trim() && !repo) throw Error('GitHub 저장소를 owner/repo 형식으로 입력하세요.')
      await save(selected, repo !== stored ? repo : undefined)
      close()
    } catch (e) {
      fail(message(e))
    } finally {
      busy(false)
    }
  }
  return (
    <dialog className="folderDialog" aria-label="작업공간 설정" ref={dialog} onCancel={close}>
      <div className="dialogTitle">
        <h2>작업공간</h2>
        <span className="grow" />
        <button aria-label="닫기" onClick={close}>
          <X />
        </button>
      </div>
      <div className="dialogBody">
        <div className="folderScope">
          <strong>{p.name}</strong>
          <span>/</span>
          <span className="truncate">{chat?.title || '새 대화'}</span>
        </div>
        <h3>이 대화의 작업 폴더</h3>
        <div className="rootList">
          {folders.map((f) => (
            <button
              key={f.id}
              title={f.path}
              aria-pressed={f.id === selected}
              disabled={running}
              onClick={() => {
                choose(f.id)
                fail('')
              }}
            >
              <Folder />
              <span>
                <strong>
                  {f.path.split('/').at(-1)}
                  {f.id === p.id ? ' · 기본' : ''}
                </strong>
                <small className="truncate">{f.path}</small>
              </span>
              {selected === f.id && <Check />}
            </button>
          ))}
          <button disabled={running} onClick={add}>
            <FolderPlus />
            작업 폴더 추가
          </button>
        </div>
        <p className="hint">
          {running
            ? '작업 중에는 폴더를 변경할 수 없습니다.'
            : '폴더를 바꾸면 다음 메시지부터 해당 위치에서 실행합니다. 터미널과 도구 탭은 폴더별로 유지됩니다.'}
        </p>
        <h3>GitHub 저장소</h3>
        {info ? (
          <div className="repoIdentity">
            <GitBranch />
            {info.branch || '로컬 폴더'}
            <span className="truncate">
              {info.repo ? info.remote + ' · ' + info.repo : 'GitHub 원격 없음'}
            </span>
          </div>
        ) : repoError ? (
          <p className="error">{repoError}</p>
        ) : (
          <Skeleton label="저장소 확인 중" rows={1} />
        )}
        <input
          aria-label="GitHub 저장소"
          value={custom}
          onChange={(e) => set({ ...edit, [selected]: e.target.value })}
          placeholder={info?.repo || 'owner/repo 또는 GitHub 주소'}
        />
        <p className="hint">
          비우면 Git 원격을 자동으로 사용합니다. 직접 입력한 저장소는 이 폴더를 쓰는 모든 대화에
          적용됩니다. Git 원격은 바뀌지 않습니다.
        </p>
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
      </div>
      <div className="footer">
        <button onClick={close}>취소</button>
        <button className="primary" disabled={pending} onClick={submit}>
          적용
        </button>
      </div>
    </dialog>
  )
}

export type LinkControls = {
  chat?: ChatItem
  links: LinkItem[]
  workspace: () => void
  changeLink: (item: LinkItem, remove: boolean) => Promise<void>
  insert: (text: string) => void
}

function State({ item }: { item: Item }) {
  const Icon = item.kind === 'issue' ? CircleDot : item.draft ? GitPullRequestDraft : GitPullRequest
  return (
    <span className={'githubState ' + (item.draft ? 'DRAFT' : item.state)}>
      <Icon />
      {item.draft ? '초안' : states[item.state] || item.state}
    </span>
  )
}

export function GitHubPanel({
  root,
  repository,
  tool,
  controls,
}: {
  root: string
  repository?: string
  tool: 'links' | 'pulls'
  controls: LinkControls
}) {
  const { links, chat, workspace, changeLink, insert } = controls
  const pulls = tool === 'pulls'
  const [revision, bump] = useState(0)
  const { info, error: repoError } = useRepo(pulls ? root : undefined, revision)
  const repo = repository || info?.repo
  const [filter, choose] = useState('open')
  const [input, type] = useState('')
  const [search, find] = useState('')
  const [list, setList] = useState<Item[]>()
  const [selected, select] = useState<LinkItem>()
  const [detail, show] = useState<Item>()
  const [error, fail] = useState('')
  const [busy, wait] = useState(false)
  const request = useRef(0)
  const linked = (item: LinkItem) => links.some((x) => sameLink(x, item))
  const refresh = () => bump((n) => n + 1)
  const listRepo = selected ? undefined : repo
  useEffect(() => {
    let live = true
    fail('')
    if (selected) {
      show(undefined)
      view<Item>({ op: 'item', project: root, url: url(selected) }).then(
        (item) => {
          if (live) show(item)
        },
        (e) => {
          if (live) fail(message(e))
        },
      )
    } else if (pulls && listRepo) {
      setList(undefined)
      view<Item[]>({ op: 'pulls', project: root, repo: listRepo, state: filter, search }).then(
        (rows) => {
          if (live) setList(rows)
        },
        (e) => {
          if (live) fail(message(e))
        },
      )
    }
    return () => {
      live = false
    }
  }, [selected, pulls, root, listRepo, search, filter, revision])
  useEffect(
    () => () => {
      request.current++
    },
    [],
  )
  async function act(fn: () => Promise<unknown>) {
    if (busy) return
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
  function link(item: LinkItem) {
    return act(() => changeLink(item, linked(item)))
  }
  function actions(item: LinkItem) {
    const on = linked(item)
    return (
      <div className="repoActions">
        <button
          className={on ? 'linked' : ''}
          disabled={busy}
          onClick={() => link(item)}
          aria-label={(on ? '연결 해제' : '대화에 연결') + ' #' + item.number}
        >
          {on ? <Unlink /> : <Link2 />}
          {on ? '연결 해제' : '대화에 연결'}
        </button>
        <button title="채팅에 넣기" onClick={() => insert(item.title + ' — ' + url(item))}>
          <MessageSquarePlus />
        </button>
        <button
          title="GitHub에서 열기"
          onClick={() => act(() => view({ op: 'openItem', project: root, url: url(item) }))}
        >
          <ArrowUpRight />
        </button>
      </div>
    )
  }
  const rows = pulls ? (repo ? list : undefined) : links
  return (
    <div className="githubPanel">
      <div className="githubHeading">
        {selected && (
          <button title="목록으로" onClick={() => select(undefined)}>
            <ArrowLeft />
          </button>
        )}
        <strong className="truncate">
          {selected
            ? selected.repo + ' #' + selected.number
            : pulls
              ? '풀 리퀘스트'
              : '연결된 항목'}
        </strong>
        <span className="grow" />
        {pulls && !selected && repo && (
          <button
            title="GitHub에서 새 풀 리퀘스트 작성"
            onClick={() => act(() => view({ op: 'newPull', project: root, repo }))}
          >
            <Plus />
          </button>
        )}
        <button title="새로고침" onClick={refresh}>
          <RefreshCw />
        </button>
      </div>
      <div className="githubScroll">
        <div className="threadScope truncate" title={chat?.title}>
          대화 · {chat?.title || '새 대화 (첫 전송 시 저장)'}
        </div>
        {!selected &&
          (pulls ? (
            <>
              <button className="repoIdentity" title="작업공간 설정" onClick={workspace}>
                <GitBranch />
                <strong className="truncate">{repo || 'GitHub 저장소 연결'}</strong>
                <span className="truncate">{info?.branch}</span>
              </button>
              {repo && (
                <form
                  className="repoSearch"
                  onSubmit={(e) => {
                    e.preventDefault()
                    find(input.trim())
                  }}
                >
                  <input
                    type="search"
                    aria-label="풀 리퀘스트 검색"
                    placeholder="제목·번호 검색"
                    value={input}
                    onChange={(e) => {
                      type(e.target.value)
                      if (!e.target.value) find('')
                    }}
                  />
                  <button title="검색">
                    <Search />
                  </button>
                  <select
                    aria-label="풀 리퀘스트 상태"
                    value={filter}
                    onChange={(e) => choose(e.target.value)}
                  >
                    <option value="open">열림</option>
                    <option value="merged">병합됨</option>
                    <option value="closed">닫힘</option>
                    <option value="all">전체</option>
                  </select>
                </form>
              )}
            </>
          ) : (
            <form
              className="repoSearch"
              onSubmit={(e) => {
                e.preventDefault()
                if (busy) return
                const ticket = ++request.current
                act(async () => {
                  const item = await view<Item>({ op: 'item', project: root, url: input.trim() })
                  if (ticket !== request.current) return
                  if (!linked(item)) await changeLink(item, false)
                  type('')
                })
              }}
            >
              <input
                aria-label="GitHub 항목 주소"
                placeholder="GitHub PR 또는 이슈 주소"
                value={input}
                disabled={busy}
                onChange={(e) => type(e.target.value)}
              />
              <button disabled={busy || !input.trim()} className="primary">
                <Link2 />
                연결
              </button>
            </form>
          ))}
        {(error || repoError) && (
          <p className="error" role="alert">
            {error || repoError}
          </p>
        )}
        {selected ? (
          <>
            {!detail && !error ? (
              <Skeleton label="상세 정보 불러오는 중" rows={6} />
            ) : (
              <>
                <article className="githubDetail">
                  {detail && <State item={detail} />}
                  <h3>{detail?.title || selected.title}</h3>
                  {detail && (
                    <>
                      <small>
                        {detail.author} · {new Date(detail.updatedAt).toLocaleString('ko-KR')}
                      </small>
                      {detail.head && (
                        <p className="branchPair">
                          {detail.head} → {detail.base}
                        </p>
                      )}
                      <div className="repoLabels">
                        {detail.review && <span>{states[detail.review] || detail.review}</span>}
                        {detail.mergeable === 'CONFLICTING' && <span>충돌</span>}
                        {detail.labels?.map((x) => (
                          <span key={x}>{x}</span>
                        ))}
                      </div>
                    </>
                  )}
                  {actions(detail || selected)}
                  {detail?.body && <p className="repoBody">{detail.body}</p>}
                  {!!detail?.checks?.length && (
                    <details>
                      <summary>검사 {detail.checks.length}개</summary>
                      {detail.checks.map((c, i) => (
                        <div className="repoStat" key={i}>
                          <span>{c.name}</span>
                          <code>{c.state}</code>
                        </div>
                      ))}
                    </details>
                  )}
                  {!!detail?.fileCount && (
                    <details>
                      <summary>
                        변경 파일 {detail.fileCount}개 · +{detail.added} −{detail.removed}
                      </summary>
                      {detail.files?.map((f) => (
                        <div key={f.path} className="repoStat">
                          <span>{f.path}</span>
                          <code>
                            +{f.additions} −{f.deletions}
                          </code>
                        </div>
                      ))}
                    </details>
                  )}
                </article>
              </>
            )}
          </>
        ) : (
          <>
            {!error && !repoError && pulls && !repo && info && (
              <p className="hint">
                이 폴더에는 GitHub 원격이 없습니다. 작업공간 설정에서 저장소를 연결하세요.
              </p>
            )}
            {!error && !repoError && pulls && !rows && (!info || repo) && (
              <Skeleton label="풀 리퀘스트 불러오는 중" rows={6} />
            )}
            {busy && !pulls && <Skeleton label="항목 연결 중" rows={2} />}
            {rows?.length === 0 && !busy && (
              <p className="hint">
                {pulls
                  ? '조건에 맞는 풀 리퀘스트가 없습니다.'
                  : '이 대화에 연결한 항목이 없습니다. 위에 주소를 붙여 넣거나 풀 리퀘스트 탭에서 연결하세요.'}
              </p>
            )}
            {rows?.map((item) => (
              <article key={url(item)} className="githubRow">
                <button className="repoItem" onClick={() => select(item)}>
                  <span className="repoMeta">
                    {'state' in item ? (
                      <State item={item as Item} />
                    ) : item.kind === 'pull' ? (
                      'PR'
                    ) : (
                      '이슈'
                    )}
                    <span className="truncate">
                      {item.repo} #{item.number}
                    </span>
                    {linked(item) && pulls && <Check />}
                  </span>
                  <strong>{item.title}</strong>
                  {'author' in item && (
                    <small className="truncate">
                      {(item as Item).author} · {(item as Item).head} → {(item as Item).base}
                    </small>
                  )}
                </button>
                {actions(item)}
              </article>
            ))}
            {pulls && list?.length === 50 && (
              <p className="hint">최근 50개를 표시합니다. 검색으로 범위를 좁히세요.</p>
            )}
          </>
        )}
      </div>
    </div>
  )
}
