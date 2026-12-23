import { useEffect, useState } from 'react'
import { ArrowLeft, ArrowRight, PanelLeftClose, PanelLeftOpen } from 'lucide-react'
import { Mark } from './appearance'
import type { Snapshot, Workspace } from './api'

type Visit = { project: string; thread: string | null }
type Props = Visit & {
  data: Snapshot
  space: Workspace
  expanded: boolean
  toggle: () => void
  appearance: () => void
  go: (id: string, thread: string | null) => void
}
export function Navigation({
  project,
  thread,
  data,
  space,
  expanded,
  toggle,
  appearance,
  go,
}: Props) {
  const [history, set] = useState<{ items: Visit[]; index: number }>({ items: [], index: -1 })
  useEffect(() => {
    if (!project) return
    set((old) => {
      const current = old.items[old.index]
      if (current?.project === project && current.thread === thread) return old
      const items = [...old.items.slice(0, old.index + 1), { project, thread }].slice(-100)
      return { items, index: items.length - 1 }
    })
  }, [project, thread])
  function target(delta: number) {
    for (let i = history.index + delta; history.items[i]; i += delta) {
      const item = history.items[i]
      if (
        space.projects.includes(item.project) &&
        (!item.thread || data.chats.some((c) => c.id === item.thread && !c.archived))
      )
        return i
    }
    return -1
  }
  function visit(index: number) {
    const item = history.items[index]
    set({ ...history, index })
    go(item.project, item.thread)
  }
  const back = target(-1),
    next = target(1)
  return (
    <div className="titlebar">
      <div className="traffic" />
      <button title="사이드바" aria-expanded={expanded} onClick={toggle}>
        {expanded ? <PanelLeftClose /> : <PanelLeftOpen />}
      </button>
      <button
        className="brandButton"
        aria-label="모양 및 아이콘"
        title="앱 아이콘 변경"
        onClick={appearance}
      >
        <Mark />
        <strong>Cadre</strong>
      </button>
      <div className="grow" />
      <button title="이전 대화" disabled={back < 0} onClick={() => visit(back)}>
        <ArrowLeft />
      </button>
      <button title="다음 대화" disabled={next < 0} onClick={() => visit(next)}>
        <ArrowRight />
      </button>
    </div>
  )
}
