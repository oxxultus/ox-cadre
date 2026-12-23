import { Skeleton } from './skeleton'
import { useEffect, useRef, useState, type KeyboardEvent } from 'react'
import { Check, ChevronDown, Gauge, LoaderCircle, RefreshCw } from 'lucide-react'
import { rpc, message, type Connection } from './api'
import './models.css'

type Choice = { id: string; name: string; efforts: string[]; defaultEffort: string | null }
const labels: Record<string, string> = {
  none: '없음',
  minimal: '최소',
  low: '낮음',
  medium: '보통',
  high: '높음',
  xhigh: '매우 높음',
  max: '최대',
  ultra: '울트라',
  persistent: '지속',
}
export function effortName(level?: string | null) {
  return level ? labels[level] || level : ''
}
type Catalog = { expires: number; request: Promise<Choice[]>; items?: Choice[] }
const cache = new Map<string, Catalog>()
const updates = new EventTarget()

export function invalidateModels(id: string) {
  cache.delete(id)
}

// Keep the CLI value intact. Only format machine-style display names.
function readable(name: string) {
  const gpt = name.match(/^gpt[- ](\d+(?:\.\d+)*)(?:[- ](.+))?$/i)
  if (gpt) return 'GPT-' + gpt[1] + (gpt[2] ? ' ' + words(gpt[2]) : '')
  return /^[a-z][\w.-]*$/.test(name) ? words(name) : name
}

function words(text: string) {
  return text.replace(/[-_]/g, ' ').replace(/(^| )[a-z]/g, (s) => s.toUpperCase())
}

export function modelName(provider: string, id: string) {
  return cache.get(provider)?.items?.find((m) => m.id === id)?.name ?? readable(id)
}

function discover(id: string) {
  const cached = cache.get(id)
  if (cached && cached.expires > Date.now()) return cached.request
  const request = rpc<Choice[]>({ op: 'providerModels', id }).then((items) =>
    items.map((m) => ({
      ...m,
      name: readable(m.name || m.id),
    })),
  )
  const entry: Catalog = { expires: Date.now() + 300_000, request }
  cache.set(id, entry)
  updates.dispatchEvent(new Event(id))
  request.then(
    (items) => {
      entry.items = items
    },
    () => {
      if (cache.get(id) === entry) cache.delete(id)
    },
  )
  return request
}

function moveFocus(e: KeyboardEvent<HTMLDivElement>) {
  const options = Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>('[role=option]'))
  const current = options.indexOf(e.target as HTMLButtonElement)
  const index = { ArrowDown: current + 1, ArrowUp: current - 1, Home: 0, End: options.length - 1 }[
    e.key
  ]
  if (index === undefined) return
  e.preventDefault()
  options[(index + options.length) % options.length]?.focus()
}

type Props = {
  connection: Connection
  value: string
  change: (id: string) => void
  finish?: () => void
  setting?: boolean
  effort?: string | null
  changeEffort?: (level: string | null) => void
}

function useCatalog(id: string) {
  const cached = cache.get(id)
  const initial = cached && cached.expires > Date.now() ? cached.items : undefined
  const [choices, setChoices] = useState<Choice[]>(initial ?? [])
  const [error, fail] = useState('')
  const [loading, wait] = useState(!initial)
  useEffect(() => {
    let live = true
    // Refresh the composer and all open pickers from the same CLI request.
    let latest: Promise<Choice[]>
    function sync() {
      const request = (latest = discover(id))
      wait(!cache.get(id)?.items)
      fail('')
      request
        .then(
          (items) => {
            if (live && latest === request) setChoices(items)
          },
          (e) => {
            if (live && latest === request) {
              setChoices([])
              fail(message(e))
            }
          },
        )
        .finally(() => {
          if (live && latest === request) wait(false)
        })
    }
    sync()
    updates.addEventListener(id, sync)
    return () => {
      live = false
      updates.removeEventListener(id, sync)
    }
  }, [id])
  return { choices, loading, error }
}

type EffortProps = {
  connection: Connection
  model: string
  value?: string | null
  change: (level: string | null) => void
}

function EffortField({
  connection,
  model,
  value,
  change,
  choice,
  loading,
  setting,
  compact,
}: EffortProps & {
  choice?: Choice
  loading: boolean
  setting?: boolean
  compact?: boolean
}) {
  const levels = choice?.efforts ?? []
  const inherited = !setting && connection.efforts?.[model]
  const base = inherited || choice?.defaultEffort
  const hint = !model
    ? '모델 선택 후 설정'
    : loading
      ? '불러오는 중'
      : !choice
        ? '모델 목록을 새로고침하세요.'
        : !levels.length
          ? '기본값만 지원'
          : ''
  const stale = !!value && !loading && !levels.includes(value)
  const disabled = !!hint && !stale
  const selected = effortName(value || base)
  const title = stale
    ? '지원되지 않는 추론 강도입니다. 다시 선택하세요.'
    : '추론 강도 · ' + (hint || value || '기본값')
  const select = (
    <select
      aria-label="추론 강도"
      disabled={disabled}
      value={value || ''}
      onChange={(e) => change(e.target.value || null)}
    >
      <option value="">기본값{base && ' · ' + effortName(base)}</option>
      {stale && (
        <option value={value} disabled>
          다시 선택 · {selected}
        </option>
      )}
      {levels.map((level) => (
        <option key={level} value={level}>
          {effortName(level)} · {level}
        </option>
      ))}
    </select>
  )
  if (compact)
    return (
      <label className="effortButton" title={title}>
        <Gauge />
        <span>{stale ? '다시 선택' : selected || '기본'}</span>
        {!disabled && <ChevronDown />}
        {select}
      </label>
    )
  return (
    <label className="effortField" title={title}>
      <span>
        <Gauge />
        추론 강도
      </span>
      {disabled && <small>{hint}</small>}
      {select}
    </label>
  )
}

export function ChatEffort(props: EffortProps) {
  const { choices, loading } = useCatalog(props.connection.id)
  return (
    <EffortField
      {...props}
      choice={choices.find((m) => m.id === props.model)}
      loading={loading}
      compact
    />
  )
}

export function ModelField({
  connection,
  value,
  change,
  finish,
  setting,
  effort,
  changeEffort,
}: Props) {
  const id = connection.id || connection.kind
  const { choices, error, loading } = useCatalog(id)
  const [family, filter] = useState('')
  const list = useRef<HTMLDivElement>(null)
  const model = value || connection.model

  useEffect(() => {
    const el = list.current!
    const selected = el.querySelector<HTMLElement>('[aria-selected=true]')
    el.scrollTop = selected
      ? Math.max(0, selected.offsetTop - (el.clientHeight - selected.offsetHeight) / 2)
      : 0
  }, [choices, family, value])

  const familyOf = (m: Choice) => m.name.match(/^GPT-[\d.]+ ([A-Za-z]+)$/)?.[1]
  const families = [...new Set(choices.map(familyOf).filter((s): s is string => !!s))]
  const base = !setting && connection.model ? modelName(id, connection.model) : ''
  const matches = family ? choices.filter((m) => familyOf(m) === family) : choices
  const missing = !!value && !loading && !error && !choices.some((m) => m.id === value)
  const rows = family ? matches : [{ id: '', name: base || '기본값 사용' }, ...choices]
  const tabStop = rows.some((m) => m.id === value) ? value : rows[0]?.id

  return (
    <>
      <div className="catalogHeader">
        {setting && <strong>기본 모델</strong>}
        <small role="status">
          {loading
            ? '불러오는 중…'
            : error
              ? '목록 조회 실패'
              : (!connection.id ? '시스템 CLI · ' : '') + '모델 ' + matches.length + '개'}
        </small>
        <button
          type="button"
          title="모델 새로고침"
          aria-label="모델 새로고침"
          aria-disabled={loading}
          onClick={() => {
            if (loading) return
            invalidateModels(id)
            filter('')
            discover(id)
          }}
        >
          {loading ? <LoaderCircle className="spin" /> : <RefreshCw />}
        </button>
      </div>
      <div className="modelMenu">
        {families.length > 1 && (
          <div role="group" aria-label="모델 계열" className="modelFamilies">
            {['', ...families].map((f) => (
              <button type="button" key={f} aria-pressed={f === family} onClick={() => filter(f)}>
                {f || '전체'}
              </button>
            ))}
          </div>
        )}
        {error ? (
          <small className="catalogError" role="alert">
            {error}
          </small>
        ) : missing ? (
          <small className="catalogError">기존 선택 · {modelName(id, value)} (목록에 없음)</small>
        ) : !loading && !choices.length ? (
          <small className="catalogError">
            표시할 모델이 없습니다. 로그인을 확인하고 새로고침하세요.
          </small>
        ) : null}
        <div
          ref={list}
          className="modelOptions"
          role="listbox"
          aria-label={setting ? '기본 모델' : '모델 선택'}
          aria-busy={loading}
          onKeyDown={moveFocus}
        >
          {loading ? (
            <Skeleton label="모델 불러오는 중" rows={4} />
          ) : (
            rows.map((m) => (
              <button
                type="button"
                key={m.id}
                role="option"
                tabIndex={tabStop === m.id ? 0 : -1}
                aria-selected={value === m.id}
                onClick={() => {
                  change(m.id)
                  finish?.()
                }}
              >
                <span className="truncate">{m.name}</span>
                {!m.id && base && <small>기본값</small>}
                {m.id === value && <Check />}
              </button>
            ))
          )}
        </div>
      </div>
      {changeEffort && (
        <EffortField
          connection={connection}
          model={model}
          choice={choices.find((m) => m.id === model)}
          loading={loading}
          setting={setting}
          value={effort}
          change={changeEffort}
        />
      )}
    </>
  )
}
