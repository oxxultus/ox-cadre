import { Skeleton } from './skeleton'
import { useImperativeHandle, useEffect, useRef, useState, type ReactNode } from 'react'
import Markdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import {
  ArrowUp,
  Square,
  AtSign,
  ChevronDown,
  GitFork,
  GitCompare,
  FolderTree,
  ScanSearch,
  Globe,
  SquareTerminal,
  Plus,
  X,
  LoaderCircle,
  SlidersHorizontal,
  ChevronRight,
  PencilLine,
  LockKeyhole,
} from 'lucide-react'
import {
  rpc,
  message,
  type LinkItem,
  type Project,
  type Chat,
  type Snapshot,
  type ModelSelection,
  type Report,
} from './api'
import { Model } from './settings'
import { ChatEffort, effortName, modelName } from './models'

import { Mark } from './appearance'
const drafts = new Map<string, string>()
type PaneProps = {
  p: Project
  thread: string | null
  data: Snapshot
  active: boolean
  split: boolean
  focus: () => void
  select: (t: string | null) => void
  close: () => void
  connections: () => void
  settings: () => void
  browser?: () => void
  bottom?: ReactNode
  terminal?: () => void
  sideId?: string
  newLinks?: LinkItem[]
  onStarted?: () => void
  insertRef?: React.Ref<(text: string) => void>
  refresh: () => Promise<unknown>
  report: Report
}
function Body({ children }: { children: string }) {
  return (
    <div className="markdown">
      <Markdown
        remarkPlugins={[remarkGfm]}
        skipHtml
        components={{
          img: ({ alt }) => <span>{alt}</span>,
          a: ({ children, href }) => (
            <span title={href}>
              {children} <code>{href}</code>
            </span>
          ),
        }}
      >
        {children}
      </Markdown>
    </div>
  )
}
const suggestions: [ReactNode, string, string][] = [
  [<FolderTree />, '구조 파악', '이 프로젝트의 구조와 주요 진입점을 정리해 줘.'],
  [<GitCompare />, '변경 검토', '현재 Git 변경 사항을 살펴보고 위험한 부분을 검토해 줘.'],
  [<ScanSearch />, '테스트 분석', '테스트 실행 방법과 보완할 점을 알려 줘.'],
]
export function Pane({
  p,
  thread,
  data,
  active,
  split,
  focus,
  select,
  close,
  settings,
  connections,
  browser,
  bottom,
  terminal,
  sideId,
  newLinks,
  onStarted,
  insertRef,
  refresh,
  report,
}: PaneProps) {
  const [chat, display] = useState<Chat>()
  const [pending, wait] = useState(false)
  const draftKey = thread || sideId || p.id
  const [draft, setText] = useState(() => drafts.get(draftKey) || '')
  function type(value: string) {
    if (value) drafts.set(draftKey, value)
    else drafts.delete(draftKey)
    setText(value)
  }
  const [override, setModel] = useState<ModelSelection>()
  const efforts = useRef(new Map<string, string | null>())
  const [auto, plan] = useState(false),
    [write, edit] = useState(false)
  const [menu, popup] = useState('')
  const area = useRef<HTMLTextAreaElement>(null),
    feed = useRef<HTMLDivElement>(null)
  const lastThread = useRef(thread)
  const current = override || p.base
  const visible = chat?.id === thread ? chat : undefined
  const running = visible?.turns.at(-1)?.status === 'running'
  const busy = pending || running || (!!thread && !visible)
  useEffect(() => edit(false), [p.root])
  useEffect(() => {
    if (lastThread.current !== thread) {
      lastThread.current = thread
      popup('')
      edit(false)
      plan(false)
      setText(drafts.get(draftKey) || '')
      efforts.current.clear()
      setModel(undefined)
    }
    if (!thread) {
      display(undefined)
      return
    }
    let stop = false,
      timer = 0,
      shown = false
    async function load() {
      try {
        const c = await rpc<Chat>({ op: 'chat', id: thread })
        if (stop) return
        const box = feed.current
        const pin = !box || box.scrollHeight - box.scrollTop - box.clientHeight < 90 || !shown
        display(c)
        shown = true
        const turn = c.turns.at(-1)
        if (turn)
          setModel(
            (old) => old || { provider: turn.provider, model: turn.model, effort: turn.effort },
          )
        if (pin)
          requestAnimationFrame(() => {
            if (box) box.scrollTop = box.scrollHeight
          })
        if (turn?.status === 'running') timer = window.setTimeout(load, 550)
        else await refresh()
      } catch (e) {
        if (!stop) report(e)
      }
    }
    load()
    return () => {
      stop = true
      clearTimeout(timer)
    }
  }, [thread, pending])
  useEffect(() => {
    if (!active) popup('')
  }, [active])
  useEffect(() => {
    const el = area.current
    if (el) {
      el.style.height = 'auto'
      el.style.height = Math.min(el.scrollHeight, 145) + 'px'
    }
  }, [draft])
  const entries = data.config.providers.entries
  const label = (id: string) => entries.find((p) => p.id === id)?.name || id
  const connection = entries.find((p) => p.id === current.provider)!
  const model = current.model || connection.model
  const selectedModel = modelName(current.provider, model)
  const available = connection.enabled && data.providers.includes(current.provider)
  const called = [
    ...new Set(
      Array.from(draft.matchAll(/(?:^|\s)@([\p{L}\p{N}_-]+)/gu), (m) => m[1].toLowerCase()),
    ),
  ]
  const willPlan =
    auto ||
    draft
      .split('\n')
      .some(
        (line) =>
          /^(병렬로 |병렬 작업 )|병렬로 진행해(줘)?$/.test(line.trim()) &&
          !/하지 ?마|말고|하지 않|하지 ?말/.test(line),
      )
  const next =
    called.length > 1
      ? called.length + '명 호출 후 취합'
      : called.length
        ? '@' + called[0] + ' 직접 호출'
        : willPlan
          ? '계획 · 병렬 실행 · 취합 (여러 번 호출)'
          : null
  function insert(value: string) {
    type(value)
    popup('')
    area.current?.focus()
  }
  useImperativeHandle(insertRef, () => (text: string) => insert(draft + (draft ? '\n' : '') + text))
  async function send() {
    if (!draft.trim() || busy) return
    if (!available) return connections()
    wait(true)
    popup('')
    try {
      const id = await rpc<string>({
        op: 'send',
        project: p.id,
        root: p.root || p.id,
        links: thread ? [] : newLinks,
        thread,
        prompt: draft,
        provider: current.provider,
        model: current.model.trim(),
        effort: current.effort,
        automatic: auto,
        write,
      })
      type('')
      edit(false)
      plan(false)
      await refresh()
      select(id)
      if (!thread) onStarted?.()
    } catch (e) {
      report(message(e))
    } finally {
      wait(false)
    }
  }
  const status = visible?.turns.at(-1)
  return (
    <section
      className={(sideId ? 'pane sideChat' : 'pane') + (active ? ' active' : '')}
      onMouseDown={focus}
      onFocus={focus}
      data-project={p.name}
      data-pid={sideId ? undefined : p.id}
    >
      {(split || sideId) && (
        <div className="bar">
          <strong title={p.path}>{p.name}</strong>
          <ChevronRight />
          <span className="truncate">
            {data.chats.find((c) => c.id === thread)?.title ||
              visible?.turns[0]?.prompt ||
              '새 대화'}
          </span>
          <div className="grow" />
          <button
            title="새 대화"
            onClick={() => {
              select(null)
              efforts.current.clear()
              setModel(undefined)
              area.current?.focus()
            }}
          >
            <Plus />
          </button>
          <button title="프로젝트 설정" onClick={settings}>
            <SlidersHorizontal />
          </button>
          {terminal && (
            <button
              title="터미널"
              aria-pressed={!!bottom}
              className={bottom ? 'selected' : ''}
              onClick={terminal}
            >
              <SquareTerminal />
            </button>
          )}
          {browser && (
            <button title="브라우저" onClick={browser}>
              <Globe />
            </button>
          )}
          {split && (
            <button title="패널 닫기" onClick={close}>
              <X />
            </button>
          )}
        </div>
      )}
      <div className="feed" ref={feed} onClick={() => popup('')}>
        {!thread ? (
          <div className="welcome">
            <Mark />
            <h1>어떤 작업을 시작할까요?</h1>
            <p>
              {p.name}에서 {connection.name}와 함께 작업합니다.
            </p>
            <div className="suggestions">
              {suggestions.map(([icon, label, text]) => (
                <button key={label} onClick={() => insert(text)}>
                  {icon}
                  {label}
                </button>
              ))}
            </div>
          </div>
        ) : !visible ? (
          <Skeleton label="대화 불러오는 중" variant="chat" rows={6} />
        ) : (
          <div className="conversation">
            {visible.turns.map((t, i) => (
              <article key={i}>
                <div className="userMsg">{t.prompt}</div>
                {t.answers.map((a, k) => (
                  <section className="answer" key={k}>
                    <div className="byline">
                      <Mark />
                      {a.name === a.provider ? label(a.provider) : '@' + a.name}
                      <small>
                        {modelName(a.provider, a.model) ||
                          (a.name === a.provider ? '' : label(a.provider))}
                        {a.effort && ' · ' + effortName(a.effort)}
                      </small>
                      {a.status === 'running' && <LoaderCircle className="spin" />}
                    </div>
                    {a.task && <p className="hint">{a.task}</p>}
                    {a.text &&
                      (a.status === 'error' ? (
                        <div className="error">{a.text}</div>
                      ) : (
                        <Body>{a.text}</Body>
                      ))}
                  </section>
                ))}
                {t.summary && (
                  <section className="answer">
                    {t.answers.length > 1 && (
                      <div className="byline">
                        <GitFork />
                        {label(t.provider)} · 결과 종합
                        {t.effort && (
                          <small>
                            {modelName(t.provider, t.model)} · {effortName(t.effort)}
                          </small>
                        )}
                      </div>
                    )}
                    <Body>{t.summary}</Body>
                  </section>
                )}
              </article>
            ))}
            {running && (
              <div className="byline">
                <LoaderCircle className="spin" />
                {!status?.answers.length
                  ? '작업 준비 중'
                  : status.answers.every((a) => a.status !== 'running')
                    ? '결과 취합 중'
                    : '응답 대기 중'}
              </div>
            )}
          </div>
        )}
      </div>
      <div className="bottom">
        <div
          className="composer"
          onBlur={(e) => {
            if (!e.currentTarget.contains(e.relatedTarget)) popup('')
          }}
        >
          {menu === 'model' && (
            <div
              className="popover modelPopover"
              onKeyDown={(e) => {
                if (e.key === 'Escape') {
                  popup('')
                  area.current?.focus()
                }
              }}
            >
              <Model
                value={current}
                finish={() => {
                  popup('')
                  area.current?.focus()
                }}
                data={data}
                update={(v) => {
                  if (model)
                    efforts.current.set(current.provider + '/' + model, current.effort ?? null)
                  setModel({ ...v, effort: efforts.current.get(v.provider + '/' + v.model) })
                  edit(false)
                }}
              />
              <button
                className="manageConnections"
                onClick={() => {
                  popup('')
                  connections()
                }}
              >
                <SlidersHorizontal />
                프로바이더 관리
              </button>
            </div>
          )}
          {menu === 'agent' && (
            <div className="popover list">
              {p.agents.map((a) => (
                <button
                  key={a.name}
                  onClick={() =>
                    insert(
                      draft.replace(/@$/, '') +
                        (draft && !draft.endsWith(' ') && !draft.endsWith('@') ? ' ' : '') +
                        '@' +
                        a.name +
                        ' ',
                    )
                  }
                >
                  @{a.name}
                  <small>
                    {[label(a.provider), modelName(a.provider, a.model), effortName(a.effort)]
                      .filter(Boolean)
                      .join(' · ')}
                  </small>
                </button>
              ))}
              <button
                onClick={() => {
                  popup('')
                  settings()
                }}
              >
                <Plus />
                에이전트 설정
              </button>
            </div>
          )}
          <textarea
            ref={area}
            rows={2}
            aria-label={p.name + ' 메시지'}
            value={draft}
            placeholder="메시지 입력 · @로 에이전트 호출"
            onChange={(e) => {
              type(e.target.value)
              popup(/(^|\s)@$/.test(e.target.value) ? 'agent' : '')
            }}
            onKeyDown={(e) => {
              if (e.key === 'Escape') popup('')
              if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault()
                send()
              }
            }}
          />
          <div className="actions">
            <button title="에이전트 호출" onClick={() => popup(menu === 'agent' ? '' : 'agent')}>
              <AtSign />
            </button>
            <button
              className={auto ? 'selected' : ''}
              aria-pressed={auto}
              title="메인 모델이 2~4개 역할로 병렬 분배"
              onClick={() => {
                if (!auto && p.agents.length < 2) {
                  settings()
                  return
                }
                plan(!auto)
                edit(false)
              }}
            >
              <GitFork />
              <span>병렬</span>
            </button>
            <button
              title="모델 선택"
              aria-expanded={menu === 'model'}
              className="modelbutton"
              onClick={() => popup(menu === 'model' ? '' : 'model')}
            >
              <b title={[connection.name, selectedModel].filter(Boolean).join(' · ')}>
                {connection.name}
                {selectedModel && ' · ' + selectedModel}
              </b>
              <ChevronDown />
            </button>
            {available && model && (
              <ChatEffort
                key={connection.id}
                connection={connection}
                model={model}
                value={current.effort}
                change={(effort) => setModel({ provider: connection.id, model, effort })}
              />
            )}
            <div className="grow" />
            <button
              disabled={connection.kind !== 'codex' || auto}
              className={write ? 'warning' : ''}
              title="Codex 단독 요청에 한해 작업 폴더에 쓰기 허용"
              onClick={() => edit(!write)}
            >
              {write ? <PencilLine /> : <LockKeyhole />}
              <span>{write ? '수정 허용' : '읽기 모드'}</span>
            </button>
            {running ? (
              <button
                className="send"
                aria-label="중지"
                onClick={() => rpc({ op: 'cancel', id: thread }).catch(report)}
              >
                <Square size={14} fill="currentColor" />
              </button>
            ) : (
              <button
                className="send"
                aria-label="전송"
                disabled={busy || !draft.trim()}
                onClick={send}
              >
                <ArrowUp />
              </button>
            )}
          </div>
        </div>
        <div className="under">
          <span>
            {next ||
              (!available ? (
                <button onClick={connections}>
                  {connection.name} {connection.enabled ? 'CLI 미설치' : '사용 꺼짐'} · 설정
                </button>
              ) : write ? (
                '이 요청에서 파일 변경 가능'
              ) : (
                '프로젝트 에이전트 ' + p.agents.length + '개'
              ))}
          </span>
          <span>Enter 전송 · ⇧ Enter 줄바꿈</span>
        </div>
      </div>
      {bottom}
    </section>
  )
}
