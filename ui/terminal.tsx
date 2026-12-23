import { useRef, useState, useEffect } from 'react'
import { TerminalSquare, X, Power } from 'lucide-react'
import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import '@xterm/xterm/css/xterm.css'
import { rpc, message, type Project } from './api'

export default function Console({ p, close }: { p: Project; close: () => void }) {
  const host = useRef<HTMLDivElement>(null)
  const [error, fail] = useState('')
  const [ended, end] = useState(false)
  useEffect(() => {
    const project = p.id
    const el = host.current!
    const term = new Terminal({
      fontSize: 13,
      fontFamily: 'Menlo, monospace',
      cursorBlink: true,
      scrollback: 4000,
      theme: { background: '#191c1e', foreground: '#ebeff0' },
    })
    const fit = new FitAddon()
    term.loadAddon(fit)
    term.open(el)
    fit.fit()
    let disposed = false,
      timer = 0,
      offset = 0
    const size = () => ({ rows: term.rows, cols: term.cols })
    const observer = new ResizeObserver(() => {
      if (el.offsetWidth > 0) fit.fit()
    })
    const onError = (e: unknown) => {
      if (!disposed) fail(message(e))
    }
    async function read() {
      const r = await rpc<{ bytes: number[]; next: number; done: boolean }>({
        op: 'termRead',
        project,
        offset,
      })
      if (disposed) return
      offset = r.next
      const next = () => {
        if (disposed) return
        if (r.done) {
          end(true)
          return
        }
        timer = window.setTimeout(() => read().catch(onError), r.bytes.length ? 14 : 90)
      }
      if (r.bytes.length) term.write(new Uint8Array(r.bytes), next)
      else next()
    }
    rpc({ op: 'termOpen', project, ...size() })
      .then(() => {
        if (disposed) return
        let queue = Promise.resolve()
        term.onData((data) => {
          queue = queue.then(() => rpc<void>({ op: 'termWrite', project, data })).catch(onError)
        })
        term.onResize(() => rpc({ op: 'termResize', project, ...size() }).catch(onError))
        observer.observe(el)
        term.focus()
        return read()
      })
      .catch(onError)
    return () => {
      disposed = true
      clearTimeout(timer)
      observer.disconnect()
      term.dispose()
    }
  }, [p.id])
  return (
    <section className="term tool">
      <div className="toolHeader">
        <TerminalSquare />
        터미널 · {p.name}
        {ended ? ' (종료됨)' : ''}
        <span className="grow" />
        <button
          title="세션 종료"
          onClick={() =>
            rpc({ op: 'termClose', project: p.id })
              .then(close)
              .catch((e) => fail(message(e)))
          }
        >
          <Power />
        </button>
        <button title="숨기기" onClick={close}>
          <X />
        </button>
      </div>
      {error && <div className="error">{error}</div>}
      <div ref={host} className="xtermContainer" />
    </section>
  )
}
