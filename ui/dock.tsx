import { Skeleton } from './skeleton'
import { lazy, Suspense, useEffect, useRef, useState, type ReactNode } from 'react'
import {
  Bot,
  FileDiff,
  Files,
  GitPullRequest,
  Globe,
  Link2,
  Maximize2,
  MessagesSquare,
  Minimize2,
  PanelBottom,
  PanelRight,
  Plus,
  Smartphone,
  SquareTerminal,
  X,
} from 'lucide-react'
import { Browser } from './panels'
import { Pane } from './chat'
import { GitHubPanel, type LinkControls } from './repository'
import { ProjectView } from './projectView'
import type { Project, Report, Snapshot } from './api'
import type { DockGroup, Tool, Tab } from './docks'
import './dock.css'

const Console = lazy(() => import('./terminal'))
const tools = {
  browser: [Globe, '브라우저', 'B'],
  terminal: [SquareTerminal, '터미널', 'T'],
  files: [Files, '파일', 'F'],
  changes: [FileDiff, '변경 사항', 'D'],
  pulls: [GitPullRequest, '풀 리퀘스트', 'P'],
  links: [Link2, '연결된 항목', 'L'],
  device: [Smartphone, '기기', 'M'],
  agents: [Bot, '서브에이전트', 'A'],
  chat: [MessagesSquare, '사이드 채팅', 'S'],
} as const

function title(t: Tab) {
  return tools[t.tool][1] + (t.number > 1 ? ' ' + t.number : '')
}

export function DockButtons({ right, bottom }: { right: DockGroup; bottom: DockGroup }) {
  return (
    <div className="dockButtons">
      {right.open && (
        <button
          title={right.large ? '오른쪽 패널 복원' : '오른쪽 패널 확대'}
          onClick={right.enlarge}
        >
          {right.large ? <Minimize2 /> : <Maximize2 />}
        </button>
      )}
      <button
        title="하단 패널"
        aria-pressed={bottom.open}
        onClick={() => {
          if (right.large) right.enlarge()
          bottom.toggle()
        }}
      >
        <PanelBottom />
      </button>
      <button title="오른쪽 패널" aria-pressed={right.open} onClick={right.toggle}>
        <PanelRight />
      </button>
    </div>
  )
}

function TabStrip({ group, controls }: { group: DockGroup; controls?: ReactNode }) {
  const bottom = group.edge === 'bottom'
  const strip = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const el = strip.current
    const tab = el?.querySelector<HTMLElement>('.toolTab.current')
    if (!el || !tab || !group.open) return
    function reveal() {
      if (!tab || !el) return
      if (tab.offsetLeft < el.scrollLeft) el.scrollLeft = tab.offsetLeft
      else if (tab.offsetLeft + tab.offsetWidth > el.scrollLeft + el.clientWidth)
        el.scrollLeft = tab.offsetLeft + tab.offsetWidth - el.clientWidth
    }
    const observer = new ResizeObserver(reveal)
    observer.observe(el)
    reveal()
    return () => observer.disconnect()
  }, [group.selected, group.open, group.tabs])
  return (
    <div className="tabStrip">
      <div
        className="toolTabs"
        role="tablist"
        aria-label={bottom ? '하단 탭' : '오른쪽 탭'}
        ref={strip}
        onWheel={(e) => {
          if (!e.deltaX) e.currentTarget.scrollLeft += e.deltaY
        }}
      >
        {group.tabs.map((t, i) => {
          const [Icon] = tools[t.tool]
          const active = group.selected === t.id
          return (
            <div className={'toolTab' + (active ? ' current' : '')} key={t.id}>
              <button
                role="tab"
                aria-selected={active}
                title={title(t)}
                tabIndex={active || (!group.selected && !i) ? 0 : -1}
                onClick={() => group.pick(t.id)}
                onKeyDown={(e) => {
                  const n = group.tabs.length
                  const next = {
                    ArrowRight: (i + 1) % n,
                    ArrowLeft: (i + n - 1) % n,
                    Home: 0,
                    End: n - 1,
                  }[e.key]
                  if (next === undefined) return
                  e.preventDefault()
                  group.pick(group.tabs[next].id)
                  strip.current?.querySelectorAll<HTMLButtonElement>('[role=tab]')[next]?.focus()
                }}
              >
                <Icon />
                <span className="truncate">{title(t)}</span>
              </button>
              <button
                className="removeTab"
                aria-label={title(t) + ' 탭 닫기'}
                title={t.tool === 'terminal' ? '탭 닫기 및 세션 종료' : '탭 닫기'}
                onClick={() => group.close(t)}
              >
                <X />
              </button>
            </div>
          )
        })}
      </div>
      <button
        title={bottom ? '새 터미널' : '새 탭'}
        onClick={() => (bottom ? group.add('terminal') : group.pick(null))}
      >
        <Plus />
      </button>
      {controls && (
        <>
          <span className="grow" />
          {controls}
        </>
      )}
      {bottom && (
        <>
          <span className="grow" />
          <button title={group.large ? '하단 패널 복원' : '하단 패널 확대'} onClick={group.enlarge}>
            {group.large ? <Minimize2 /> : <Maximize2 />}
          </button>
          <button title="숨기기" aria-label="하단 패널 숨기기" onClick={group.hide}>
            <X />
          </button>
        </>
      )}
    </div>
  )
}

function Frame({
  group,
  children,
  controls,
}: {
  group: DockGroup
  children: ReactNode
  controls?: ReactNode
}) {
  const right = group.edge === 'right'
  const pref = right ? 'rightPanelWidth' : 'bottomPanelHeight'
  const defaultSize = right ? 44 : 34
  const clamp = (size: number) => Math.max(right ? 24 : 18, Math.min(70, Math.round(size)))
  const [size, resize] = useState(() => clamp(Number(localStorage.getItem(pref)) || defaultSize))
  function change(value: number) {
    const next = clamp(value)
    resize(next)
    localStorage.setItem(pref, String(next))
  }
  return (
    <section
      className={'dock ' + group.edge + 'Dock' + (group.large ? ' maximized' : '')}
      aria-label={right ? '오른쪽 패널' : '하단 패널'}
      hidden={!group.open}
      style={right ? { width: size + '%' } : { height: size + '%' }}
    >
      {!group.large && (
        <div
          role="separator"
          className="dockGrip"
          tabIndex={0}
          aria-orientation={right ? 'vertical' : 'horizontal'}
          aria-label={right ? '오른쪽 패널 너비' : '하단 패널 높이'}
          aria-valuemin={right ? 24 : 18}
          aria-valuemax={70}
          aria-valuenow={size}
          onDoubleClick={() => change(defaultSize)}
          onPointerDown={(e) => e.currentTarget.setPointerCapture(e.pointerId)}
          onPointerMove={(e) => {
            if (!e.currentTarget.hasPointerCapture(e.pointerId)) return
            const rect = e.currentTarget.parentElement!.parentElement!.getBoundingClientRect()
            change(
              100 *
                (right
                  ? (rect.right - e.clientX) / rect.width
                  : (rect.bottom - e.clientY) / rect.height),
            )
          }}
          onKeyDown={(e) => {
            const delta = right
              ? { ArrowLeft: 2, ArrowRight: -2 }[e.key]
              : { ArrowUp: 2, ArrowDown: -2 }[e.key]
            if (delta) {
              e.preventDefault()
              change(size + delta)
            }
          }}
        />
      )}
      <TabStrip group={group} controls={controls} />
      {children}
    </section>
  )
}

function Launcher({
  group,
  p,
  startSideChat,
}: {
  group: DockGroup
  p: Project
  startSideChat: () => void
}) {
  const el = useRef<HTMLDivElement>(null)
  useEffect(() => {
    el.current?.focus({ preventScroll: true })
  }, [])
  return (
    <div
      ref={el}
      tabIndex={-1}
      className="launchTool"
      onKeyDown={(e) => {
        if (e.metaKey || e.ctrlKey || e.altKey || e.nativeEvent.isComposing) return
        if (e.key === 'Escape') {
          const tab = group.tabs.at(-1)
          if (tab) group.pick(tab.id)
          else group.hide()
          return
        }
        const button = [
          ...e.currentTarget.querySelectorAll<HTMLButtonElement>('button:enabled'),
        ].find((b) => b.dataset.key === e.key.toUpperCase())
        if (button) {
          e.preventDefault()
          button.click()
        }
      }}
    >
      <div>
        <h3>화면 열기</h3>
        {Object.entries(tools).map(([tool, [Icon, label, key]]) => (
          <button
            key={tool}
            data-key={key}
            disabled={tool === 'agents' && !p.agents.length}
            onClick={() => {
              if (tool === 'chat') startSideChat()
              group.add(tool as Tool)
            }}
          >
            <Icon />
            {label}
            <span className="grow" />
            <kbd>{key}</kbd>
          </button>
        ))}
      </div>
    </div>
  )
}

export function BottomDock({ group, p }: { group: DockGroup; p: Project }) {
  const tab = group.tabs.find((t) => t.id === group.selected)
  if (!group.open || !tab) return null
  return (
    <Frame group={group}>
      <Suspense fallback={<Skeleton label="터미널 여는 중" />}>
        <Console key={tab.id} p={p} session={tab.number} />
      </Suspense>
    </Frame>
  )
}

type RightProps = {
  linkControls: LinkControls
  controls: ReactNode
  startSideChat: () => void
  p: Project
  group: DockGroup
  active: boolean
  obscured: boolean
  data: Snapshot
  settings: () => void
  connections: () => void
  refresh: () => Promise<unknown>
  report: Report
}

function SideChat({
  p,
  data,
  settings,
  connections,
  refresh,
  report,
  tab,
  active,
}: RightProps & { tab: Tab }) {
  const [thread, select] = useState<string | null>(null)
  return (
    <Pane
      p={p}
      thread={thread}
      select={select}
      sideId={tab.id}
      active={active}
      data={data}
      settings={settings}
      connections={connections}
      refresh={refresh}
      report={report}
      split={false}
      focus={() => {}}
      close={() => {}}
    />
  )
}

export function RightDock(props: RightProps) {
  const { group, p, active, obscured } = props
  const visible = active && group.open
  if (!visible && !group.tabs.length) return null
  return (
    <Frame group={{ ...group, open: visible }} controls={props.controls}>
      {visible && !group.selected && (
        <Launcher group={group} p={p} startSideChat={props.startSideChat} />
      )}
      {group.tabs.map((tab) => {
        const shown = visible && group.selected === tab.id
        return (
          <div
            key={tab.id}
            className="dockPage"
            role="tabpanel"
            aria-label={title(tab)}
            hidden={!shown}
          >
            {tab.tool === 'browser' ? (
              <Browser
                p={p}
                tab={tab.id}
                hidden={!shown || obscured}
                close={() => group.close(tab)}
              />
            ) : tab.tool === 'terminal' ? (
              shown && (
                <Suspense fallback={<Skeleton label="터미널 여는 중" />}>
                  <Console p={p} session={tab.number} />
                </Suspense>
              )
            ) : tab.tool === 'chat' ? (
              <SideChat {...props} tab={tab} active={shown} />
            ) : tab.tool === 'links' || tab.tool === 'pulls' ? (
              active && (
                <GitHubPanel
                  key={
                    tab.tool === 'pulls'
                      ? props.data.repositories[p.root || p.id] || 'auto'
                      : props.linkControls.chat?.id || 'draft'
                  }
                  repository={props.data.repositories[p.root || p.id]}
                  root={p.root || p.id}
                  tool={tab.tool}
                  controls={props.linkControls}
                />
              )
            ) : (
              <ProjectView p={p} tool={tab.tool} settings={props.settings} />
            )}
          </div>
        )
      })}
    </Frame>
  )
}
