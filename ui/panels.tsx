import { useRef, useState, useEffect } from 'react'
import { ArrowLeft, RotateCw, Globe, X, ArrowRight } from 'lucide-react'
import { message, type Project } from './api'
export function Browser({ p, close, hidden }: { p: Project; close: () => void; hidden: boolean }) {
  const [url, set] = useState('http://localhost:3000')
  const [error, fail] = useState('')
  const el = useRef<HTMLDivElement>(null)
  const project = p.id
  function run(op: string, address?: string) {
    const b = el.current?.getBoundingClientRect()
    const bounds = b && {
      x: Math.round(b.x),
      y: Math.round(b.y),
      w: Math.round(b.width),
      h: Math.round(b.height),
    }
    return window.cadre
      .browser({ op, project, bounds, url: address })
      .catch((e) => fail(message(e)))
  }
  useEffect(() => {
    const listener = window.cadre.onBrowser((r) => {
      if (r.url && r.url !== 'about:blank') set(r.url)
      if (r.error) fail(r.error)
    })
    return () => {
      listener()
      window.cadre.browser({ op: 'close', project })
    }
  }, [project])
  useEffect(() => {
    const sync = () => run(hidden ? 'hide' : 'resize')
    const obs = new ResizeObserver(sync)
    obs.observe(el.current!)
    sync()
    return () => obs.disconnect()
  }, [hidden, project])
  return (
    <section className="web tool">
      <form
        className="toolHeader"
        onSubmit={(e) => {
          e.preventDefault()
          fail('')
          run('open', url.trim())
        }}
      >
        <button type="button" title="뒤로" onClick={() => run('back')}>
          <ArrowLeft />
        </button>
        <button type="button" title="새로고침" onClick={() => run('reload')}>
          <RotateCw />
        </button>
        <input
          aria-label="웹 주소"
          type="url"
          required
          value={url}
          onFocus={(e) => e.target.select()}
          onChange={(e) => set(e.target.value)}
        />
        <button title="열기">
          <ArrowRight />
        </button>
        <button type="button" title="브라우저 닫기" onClick={close}>
          <X />
        </button>
      </form>
      {error && <div className="error">{error}</div>}
      <div className="webcontent" ref={el}>
        <Globe />
        <p>웹 주소를 입력하고 Enter를 누르세요.</p>
      </div>
    </section>
  )
}
