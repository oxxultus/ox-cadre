import { Skeleton } from './skeleton'
import { useRef, useState, useEffect } from 'react'
import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import '@xterm/xterm/css/xterm.css'
import { rpc, message, type Project } from './api'

export type AuthSession = { id: string; logout: boolean; done: (success: boolean) => void }
export default function Console(props: { p: Project; session: number } | { auth: AuthSession }) {
  const auth = 'auth' in props ? props.auth : undefined
  const pid = 'p' in props ? (props.p.root ?? props.p.id) : ''
  const session = 'session' in props ? props.session : 1
  const host = useRef<HTMLDivElement>(null)
  const [error, fail] = useState('')
  const [ready, setReady] = useState(false)
  const [ended, end] = useState(false)
  useEffect(() => {
    let project = pid
    const el = host.current!
    const scheme = matchMedia('(prefers-color-scheme: dark)')
    const palette = () =>
      auth || scheme.matches
        ? { background: '#171717', foreground: '#ececec', cursor: '#ececec' }
        : {
            background: '#ffffff',
            foreground: '#24262b',
            cursor: '#22364c',
            black: '#20242a',
            green: '#137435',
            blue: '#1450b6',
            cyan: '#087997',
            yellow: '#906300',
            brightGreen: '#137435',
            brightBlue: '#1450b6',
            brightYellow: '#906300',
            brightCyan: '#087997',
          }
    const term = new Terminal({
      fontSize: 13,
      fontFamily: 'Menlo, monospace',
      cursorBlink: true,
      scrollback: auth ? 200 : 4000,
      theme: palette(),
    })
    const recolor = () => {
      term.options.theme = palette()
    }
    scheme.addEventListener('change', recolor)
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
    function release() {
      if (auth && project) {
        void rpc({ op: 'termClose', project }).catch(() => {})
        project = ''
      }
    }
    const onError = (e: unknown) => {
      if (!disposed) {
        fail(message(e))
        release()
      }
    }
    async function read() {
      const r = await rpc<{ bytes: number[]; next: number; done: boolean; success: boolean }>({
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
          release()
          auth?.done(r.success)
          return
        }
        timer = window.setTimeout(() => read().catch(onError), r.bytes.length ? 14 : 90)
      }
      if (r.bytes.length) term.write(new Uint8Array(r.bytes), next)
      else next()
    }
    const opening = auth
      ? rpc<string>({ op: 'authOpen', id: auth.id, logout: auth.logout, ...size() })
      : rpc<string>({ op: 'termOpen', project, session, ...size() })
    opening
      .then((id) => {
        project = id
        if (disposed) return release()
        let queue = Promise.resolve()
        term.onData((data) => {
          queue = queue
            .then(() =>
              project && !disposed ? rpc<void>({ op: 'termWrite', project, data }) : undefined,
            )
            .catch(onError)
        })
        term.onResize(() => {
          if (project) rpc({ op: 'termResize', project, ...size() }).catch(onError)
        })
        observer.observe(el)
        setReady(true)
        term.focus()
        return read()
      })
      .catch(onError)
    return () => {
      disposed = true
      clearTimeout(timer)
      scheme.removeEventListener('change', recolor)
      observer.disconnect()
      release()
      term.dispose()
    }
  }, [pid, session, auth])
  if ('auth' in props)
    return (
      <div className="authConsole">
        {error && (
          <div className="error" role="alert">
            {error}
          </div>
        )}
        <div ref={host} className="xtermContainer" />
      </div>
    )
  return (
    <section className="term tool">
      {!ready && !error && <Skeleton label="터미널 여는 중" rows={2} />}
      {ended && <small role="status">세션이 종료되었습니다. + 버튼으로 새 터미널을 여세요.</small>}
      {error && <div className="error">{error}</div>}
      <div ref={host} className="xtermContainer" />
    </section>
  )
}
