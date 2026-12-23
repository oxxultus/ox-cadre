import { useState } from 'react'
import { rpc, type Report } from './api'

export type Tool =
  'browser' | 'terminal' | 'files' | 'changes' | 'device' | 'agents' | 'chat' | 'pulls' | 'links'
export type Tab = { id: string; tool: Tool; number: number }
type Edge = 'right' | 'bottom'
type Group = { tabs: Tab[]; open: boolean; selected: string | null; large: boolean }
type Layout = Record<Edge, Group>
const empty: Group = { tabs: [], open: false, selected: null, large: false }
const initial = { right: empty, bottom: empty }

export function useDocks(report: Report) {
  const [layouts, set] = useState<Record<string, Layout>>({})

  function group(project: string, edge: Edge) {
    const layout = layouts[project] ?? initial
    const state = layout[edge]
    function update(change: (old: Group) => Group) {
      set((prev) => {
        const layout = prev[project] ?? initial
        return { ...prev, [project]: { ...layout, [edge]: change(layout[edge]) } }
      })
    }
    function pick(selected: string | null) {
      update((old) => ({ ...old, open: true, selected }))
    }
    function nextNumber(tool: Tool) {
      const used = new Set(
        [...layout.right.tabs, ...layout.bottom.tabs]
          .filter((t) => t.tool === tool)
          .map((t) => t.number),
      )
      let number = 1
      while (used.has(number)) number++
      return number
    }
    async function run(command: string) {
      const session = nextNumber('terminal')
      try {
        await rpc({ op: 'termOpen', project, session, command, rows: 24, cols: 80 })
        add('terminal')
      } catch (error) {
        report(error)
      }
    }
    function add(tool: Tool) {
      const id = crypto.randomUUID()
      const number = nextNumber(tool)
      set((prev) => {
        const layout = prev[project] ?? initial
        const panel = layout[edge]
        const tabs = [...panel.tabs, { id, tool, number }]
        return {
          ...prev,
          [project]: { ...layout, [edge]: { ...panel, open: true, selected: id, tabs } },
        }
      })
    }
    function hide() {
      update((old) => ({ ...old, open: false, large: false }))
    }
    function toggle() {
      if (state.open) hide()
      else if (edge === 'bottom' && !state.tabs.length) add('terminal')
      else pick(state.selected)
    }
    function browser() {
      const tab =
        state.tabs.find((t) => t.tool === 'browser' && t.id === state.selected) ??
        state.tabs.find((t) => t.tool === 'browser')
      if (!tab) add('browser')
      else if (state.open && state.selected === tab.id) hide()
      else pick(tab.id)
    }
    async function close(tab: Tab) {
      if (tab.tool === 'terminal') {
        const key = tab.number === 1 ? project : project + ':' + tab.number
        try {
          await rpc({ op: 'termClose', project: key })
        } catch (error) {
          report(error)
          return
        }
      }
      update((old) => {
        const index = old.tabs.findIndex((t) => t.id === tab.id)
        const tabs = old.tabs.filter((t) => t.id !== tab.id)
        const selected =
          old.selected === tab.id ? ((tabs[index] ?? tabs.at(-1))?.id ?? null) : old.selected
        if (!tabs.length && edge === 'bottom') return empty
        return { ...old, tabs, selected }
      })
    }
    return {
      ...state,
      edge,
      run,
      pick,
      add,
      close,
      browser,
      hide,
      toggle,
      enlarge: () => update((old) => ({ ...old, large: !old.large })),
    }
  }
  return { group, projects: Object.keys(layouts) }
}

export type DockGroup = ReturnType<ReturnType<typeof useDocks>['group']>
