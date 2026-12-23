import { useEffect, useRef, useState, type ReactNode } from 'react'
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
  providers,
  message,
  type Project,
  type Chat,
  type Snapshot,
  type Provider,
  type Report,
} from './api'
import { Model } from './settings'
import { lazy, Suspense } from 'react'

export function Mark() {
  return (
    <svg
      className="mark"
      viewBox="0 0 48 48"
      fill="none"
      stroke="currentColor"
      strokeWidth="4.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path opacity=".65" d="M39 10H34V5H6v29h4" />
      <path d="M41 20v-5H16v27h25v-6M27 28h11" />
    </svg>
  )
}
const drafts = new Map<string, string>()
const Console = lazy(() => import('./terminal'))
type PaneProps = {
  p: Project
  thread: string | null
  data: Snapshot
  active: boolean
  split: boolean
  focus: () => void
  select: (t: string | null) => void
  close: () => void
  settings: () => void
  browser: () => void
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
  browser,
  refresh,
  report,
}: PaneProps) {
  const [chat, display] = useState<Chat>()
  const [pending, wait] = useState(false)
  const draftKey = thread || p.id
  const [draft, setText] = useState(() => drafts.get(draftKey) || '')
  function type(value: string) {
    if (value) drafts.set(draftKey, value)
    else drafts.delete(draftKey)
    setText(value)
  }
  const [override, setModel] = useState<{ provider: Provider; model: string }>()
  const [auto, plan] = useState(false),
    [write, edit] = useState(false)
  const [menu, popup] = useState(''),
    [terminal, toggleTerm] = useState(false)
  const area = useRef<HTMLTextAreaElement>(null),
    feed = useRef<HTMLDivElement>(null)
  const lastThread = useRef(thread)
  const current = override || p.base
  const visible = chat?.id === thread ? chat : undefined
  const running = visible?.turns.at(-1)?.status === 'running'
  const busy = pending || running || (!!thread && !visible)
  useEffect(() => {
    if (lastThread.current !== thread) {
      lastThread.current = thread
      popup('')
      edit(false)
      plan(false)
      setText(drafts.get(draftKey) || '')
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
        if (turn) setModel((old) => old || { provider: turn.provider, model: turn.model })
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
  const available = data.providers.includes(current.provider)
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
  async function send() {
    if (!draft.trim() || busy) return
    wait(true)
    popup('')
    try {
      const id = await rpc<string>({
        op: 'send',
        project: p.id,
        thread,
        prompt: draft,
        provider: current.provider,
        model: current.model.trim(),
        automatic: auto,
        write,
      })
      type('')
      edit(false)
      plan(false)
      select(id)
      await refresh()
    } catch (e) {
      report(message(e))
    } finally {
      wait(false)
    }
  }
  const status = visible?.turns.at(-1)
  return (
    <section
      className={'pane' + (active ? ' active' : '')}
      onMouseDown={focus}
      onFocus={focus}
      data-project={p.name}
    >
      <div className="bar">
        <strong title={p.path}>{p.name}</strong>
        <ChevronRight />
        <span className="truncate">{visible?.turns[0]?.prompt || '새 대화'}</span>
        <div className="grow" />
        <button
          title="새 대화"
          onClick={() => {
            select(null)
            setModel(undefined)
            area.current?.focus()
          }}
        >
          <Plus />
        </button>
        <button title="프로젝트 설정" onClick={settings}>
          <SlidersHorizontal />
        </button>
        <button
          title="터미널"
          className={terminal ? 'selected' : ''}
          onClick={() => toggleTerm(!terminal)}
        >
          <SquareTerminal />
        </button>
        <button title="브라우저" onClick={browser}>
          <Globe />
        </button>
        {split && (
          <button title="패널 닫기" onClick={close}>
            <X />
          </button>
        )}
      </div>
      <div className="feed" ref={feed} onClick={() => popup('')}>
        {!thread ? (
          <div className="welcome">
            <Mark />
            <h1>어떤 작업을 시작할까요?</h1>
            <p>
              {p.name}에서 {providers[current.provider]}와 함께 작업합니다.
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
          <div className="welcome">불러오는 중…</div>
        ) : (
          <div className="conversation">
            {visible.turns.map((t, i) => (
              <article key={i}>
                <div className="userMsg">{t.prompt}</div>
                {t.answers.map((a, k) => (
                  <section className="answer" key={k}>
                    <div className="byline">
                      <Mark />
                      {a.name === a.provider ? providers[a.provider] : '@' + a.name}
                      <small>
                        {a.model || (a.name === a.provider ? '' : providers[a.provider])}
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
                        {providers[t.provider]} · 결과 종합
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
            <div className="popover">
              <h3>다음 요청의 모델</h3>
              <Model
                value={current}
                available={data.providers}
                update={(v) => {
                  setModel(v)
                  edit(false)
                }}
              />
              <small>선택한 모델이 답변과 병렬 작업 조율을 담당합니다.</small>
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
                  <small>{a.model || providers[a.provider]}</small>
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
              className="modelbutton"
              onClick={() => popup(menu === 'model' ? '' : 'model')}
            >
              <b>{current.model || providers[current.provider]}</b>
              <ChevronDown />
            </button>
            <div className="grow" />
            <button
              disabled={current.provider !== 'codex' || auto}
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
              (!available
                ? providers[current.provider] + ' CLI 미설치'
                : write
                  ? '이 요청에서 파일 변경 가능'
                  : '프로젝트 에이전트 ' + p.agents.length + '개')}
          </span>
          <span>Enter 전송 · ⇧ Enter 줄바꿈</span>
        </div>
      </div>
      {terminal && (
        <Suspense>
          <Console p={p} close={() => toggleTerm(false)} />
        </Suspense>
      )}
    </section>
  )
}
