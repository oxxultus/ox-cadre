import { Skeleton } from './skeleton'
import { lazy, Suspense, useEffect, useRef, useState, type ReactNode } from 'react'
import {
  ArrowLeft,
  BookOpen,
  Bot,
  Cable,
  Check,
  ChevronRight,
  CircleHelp,
  Hexagon,
  Layers3,
  LogIn,
  LogOut,
  Palette,
  Plus,
  RefreshCw,
  Sparkle,
  Sun,
} from 'lucide-react'
import { drivers, rpc, message, type Connection, type Driver, type Project } from './api'
import { Modal, type Common } from './settings'
import { Mark } from './appearance'
import type { AuthSession } from './terminal'
import './preferences.css'
import { ModelField, effortName, invalidateModels, modelName } from './models'

const Console = lazy(() => import('./terminal'))
const pages = [
  ['providers', '프로바이더', Cable],
  ['appearance', '모양 및 아이콘', Palette],
  ['skills', '스킬 보관함', BookOpen],
  ['spaces', '프로젝트 그룹', Layers3],
  ['settings', '에이전트와 도구', Bot],
] as const
export type Page = (typeof pages)[number][0]
export function Preferences({
  page,
  change,
  project,
  close,
  children,
}: {
  page: Page
  change: (v: Page) => void
  project?: Project
  close: () => void
  children: ReactNode
}) {
  const ref = useRef<HTMLDialogElement>(null)
  useEffect(() => {
    const dialog = ref.current!
    dialog.showModal()
    return () => dialog.close()
  }, [])
  const link = ([key, name, Icon]: (typeof pages)[number]) => (
    <button
      key={key}
      aria-current={key === page ? 'page' : undefined}
      onClick={() => {
        if (key === page) return
        if (
          ref.current?.querySelector('[data-unsaved=true]') &&
          !window.confirm('저장하지 않은 변경 사항을 버리고 이동할까요?')
        )
          return
        change(key)
      }}
    >
      <Icon />
      {name}
    </button>
  )
  return (
    <dialog className="preferences" aria-label="설정" ref={ref} onCancel={close}>
      <div className="settingsRail">
        <strong>
          <Mark />
          Cadre
        </strong>
        <nav aria-label="설정 메뉴">
          <small>앱 설정</small>
          {pages.slice(0, 3).map(link)}
          <small>작업 환경</small>
          {link(pages[3])}
          {project && link(pages[4])}
        </nav>
        {project && (
          <div className="scope">
            <small>현재 프로젝트</small>
            <span className="truncate" title={project.path}>
              {project.name}
            </span>
          </div>
        )}
      </div>
      {children}
    </dialog>
  )
}
const states = {
  checking: '확인 중',
  connected: '로그인됨',
  signedOut: '로그인 필요',
  missing: 'CLI 미설치',
  interactive: 'CLI에서 확인',
  unknown: '확인 실패',
  disabled: '사용 꺼짐',
} as const
type Status = keyof typeof states
const icons = { codex: Hexagon, claude: Sun, gemini: Sparkle }
function DriverMark({ kind }: { kind: Driver }) {
  const Icon = icons[kind]
  return (
    <span className={'driverMark ' + kind}>
      <Icon />
    </span>
  )
}
function ConnectionRow({
  entry,
  primary,
  edit,
  authorize,
  revision,
}: {
  entry: Connection
  primary: boolean
  edit: () => void
  authorize: () => void
  revision: number
}) {
  const [state, set] = useState<Status>('checking')
  const { id, enabled, name, kind, model } = entry
  useEffect(() => {
    let live = true
    set('checking')
    rpc<Status>({ op: 'providerStatus', id })
      .then((status) => {
        if (live) set(status)
      })
      .catch(() => {
        if (live) set('unknown')
      })
    return () => {
      live = false
    }
  }, [id, enabled, revision])
  const login = state === 'signedOut' || state === 'interactive' || state === 'unknown'
  return (
    <div className="connection">
      <button className="connectionInfo" onClick={edit} aria-label={name + ' 설정'}>
        <DriverMark kind={kind} />
        <span className="connectionLabel">
          <span className="row">
            <strong className="truncate">{name}</strong>
            <ChevronRight className="connectionMore" />
            {primary && <small className="primaryTag">기본</small>}
          </span>
          <small className="truncate">
            {id === kind ? '시스템 CLI' : drivers[kind] + ' · 추가 프로필'} ·{' '}
            {modelName(id, model) || '기본 모델'}
            {entry.efforts?.[model] && ' · ' + effortName(entry.efforts[model])}
          </small>
        </span>
      </button>
      <span role="status" className={'authStatus ' + state}>
        {state === 'checking' ? (
          <Skeleton label="연결 확인 중" variant="inline" rows={1} />
        ) : (
          <>
            <i />
            {states[state]}
          </>
        )}
      </span>
      {login ? (
        <button className="outline" onClick={authorize} aria-label={name + ' 로그인'}>
          {kind === 'gemini' ? '인증 관리' : '로그인'}
        </button>
      ) : (
        <button className="outline" onClick={edit} aria-label={name + ' 관리'}>
          관리
        </button>
      )}
    </div>
  )
}

export function ProviderSettings({ data, close, refresh }: Common) {
  const { entries, primary } = data.config.providers
  const [edit, select] = useState<Connection>()
  const [makeDefault, choose] = useState(false)
  const [error, fail] = useState('')
  const [revision, bump] = useState(0)
  const [pending, busy] = useState(false)
  const [session, setSession] = useState<AuthSession>()
  const [notice, notify] = useState('')
  const current = entries.find((v) => v.id === edit?.id)
  function show(item?: Connection) {
    fail('')
    notify('')
    select(item)
    choose(item?.id === primary)
  }
  async function save() {
    if (!edit || pending) return
    busy(true)
    try {
      const id = await rpc<string>({
        op: 'saveProvider',
        entry: edit,
        primary: makeDefault,
        rev: data.config.rev,
      })
      invalidateModels(id)
      await refresh()
      show()
      if (!edit.id && data.providers.includes(edit.kind)) start({ ...edit, id }, false)
    } catch (e) {
      fail(message(e))
    } finally {
      busy(false)
    }
  }
  function start(item: Connection, logout: boolean) {
    if (
      logout &&
      !window.confirm(
        item.name +
          (item.id === item.kind
            ? '에서 로그아웃하면 다른 앱에서 공유하는 CLI 계정도 로그아웃됩니다.'
            : '에서 로그아웃합니다.') +
          ' 계속할까요?',
      )
    )
      return
    show()
    invalidateModels(item.id)
    setSession({
      id: item.id,
      logout,
      done: (success) => {
        if (!success) {
          fail('인증 명령이 완료되지 않았습니다. 아래 CLI 메시지를 확인하세요.')
          return
        }
        setSession(undefined)
        notify(item.name + ' 인증 절차가 종료되었습니다.')
      },
    })
  }
  const target = entries.find((p) => p.id === session?.id)
  const dirty =
    !!edit &&
    (!current ||
      current.name !== edit.name ||
      current.model !== edit.model ||
      JSON.stringify(current.efforts) !== JSON.stringify(edit.efforts) ||
      current.enabled !== edit.enabled ||
      makeDefault !== (current.id === primary))
  return (
    <Modal title="프로바이더" close={close}>
      {session && target ? (
        <div className="dialogBody providerBody">
          <div className="row">
            <DriverMark kind={target.kind} />
            <h2 className="truncate">
              {target.name} {session.logout ? '로그아웃' : '로그인'}
            </h2>
          </div>
          <p>
            {target.kind === 'gemini'
              ? 'CLI에서 인증 방식을 선택하세요. 로그인된 계정을 바꾸려면 /auth, 마치려면 /quit을 입력하세요.'
              : session.logout
                ? 'CLI에서 로그아웃하고 있습니다.'
                : '브라우저에서 인증을 완료하세요. CLI가 코드를 요청하면 아래 터미널에 입력하세요.'}
          </p>
          {error && (
            <div role="alert" className="error">
              {error}
            </div>
          )}
          <Suspense fallback={<Skeleton label="인증 터미널 여는 중" />}>
            <Console auth={session} />
          </Suspense>
          <div className="row">
            <small className="grow">설정을 닫거나 10분이 지나면 인증 세션이 종료됩니다.</small>
            <button
              className="outline"
              onClick={() => {
                setSession(undefined)
                show()
              }}
            >
              {error ? '목록으로' : '인증 종료'}
            </button>
          </div>
        </div>
      ) : edit ? (
        <>
          <div className="dialogBody providerBody" data-unsaved={dirty}>
            <button
              className="backToList"
              onClick={() => {
                if (!dirty || window.confirm('저장하지 않은 변경 사항을 버리고 이동할까요?')) show()
              }}
            >
              <ArrowLeft />
              목록으로
            </button>
            <div className="row">
              <DriverMark kind={edit.kind} />
              <h2 className="truncate">{current?.name || '프로바이더 추가'}</h2>
            </div>
            {!current && (
              <div role="group" className="drivers" aria-label="CLI 선택">
                {(Object.keys(drivers) as Driver[]).map((kind) => (
                  <button
                    key={kind}
                    aria-pressed={kind === edit.kind}
                    onClick={() => select({ ...edit, kind, model: '', efforts: {} })}
                  >
                    <DriverMark kind={kind} />
                    {drivers[kind]}
                  </button>
                ))}
              </div>
            )}
            <div className="providerForm">
              <label>
                표시 이름
                <input
                  value={edit.name}
                  maxLength={40}
                  onChange={(e) => select({ ...edit, name: e.target.value })}
                  placeholder={'예시 · ' + drivers[edit.kind] + ' 업무용'}
                />
              </label>
              <ModelField
                key={edit.id || edit.kind}
                setting
                connection={edit}
                value={edit.model}
                change={(model) => select({ ...edit, model })}
                effort={edit.efforts?.[edit.model]}
                changeEffort={(level) => {
                  const efforts = { ...edit.efforts }
                  if (level) efforts[edit.model] = level
                  else delete efforts[edit.model]
                  select({ ...edit, efforts })
                }}
              />
            </div>
            <p>추론 강도는 모델별로 저장됩니다. 채팅이나 에이전트에서 따로 바꿀 수 있습니다.</p>
            <label className="prefLine">
              <span>새 프로젝트의 기본 프로바이더</span>
              <input
                type="checkbox"
                disabled={!edit.enabled || edit.id === primary}
                checked={makeDefault}
                onChange={(e) => choose(e.target.checked)}
              />
            </label>
            {current && (
              <label className="prefLine">
                <span>이 프로바이더 사용</span>
                <input
                  type="checkbox"
                  disabled={makeDefault}
                  checked={edit.enabled}
                  onChange={(e) => select({ ...edit, enabled: e.target.checked })}
                />
              </label>
            )}
            <div className="accountBox">
              <h3>{edit.id === edit.kind ? '시스템 CLI 계정' : '별도 CLI 프로필'}</h3>
              <p>
                {edit.id === edit.kind
                  ? '터미널과 같은 계정을 사용합니다. 계정을 추가하면 CLI 설정 폴더를 분리할 수 있습니다.'
                  : '이 프로필 전용 설정 폴더를 사용합니다. 로그인 정보는 해당 CLI가 관리합니다.'}
              </p>
              {!data.providers.includes(edit.kind) ? (
                <p className="missingHint">
                  <CircleHelp />
                  {drivers[edit.kind]} 설치 후 다시 확인하세요. 실행 명령은 <code>{edit.kind}</code>
                  입니다.
                </p>
              ) : (
                current?.enabled && (
                  <div className="row">
                    <button
                      className="outline"
                      disabled={dirty}
                      onClick={() => start(current, false)}
                    >
                      <LogIn />
                      {current.kind === 'gemini' ? '인증 관리' : '로그인'}
                    </button>
                    {current.kind !== 'gemini' && (
                      <button disabled={dirty} onClick={() => start(current, true)}>
                        <LogOut />
                        로그아웃
                      </button>
                    )}
                  </div>
                )
              )}
            </div>
          </div>
          <div className="footer">
            {error && (
              <div className="error" role="alert">
                {error}
              </div>
            )}
            <button onClick={() => show()} disabled={pending}>
              취소
            </button>
            <button
              className="primary"
              disabled={pending || !edit.name.trim() || !dirty}
              onClick={save}
            >
              {current ? '저장' : data.providers.includes(edit.kind) ? '추가하고 로그인' : '추가'}
            </button>
          </div>
        </>
      ) : (
        <div className="dialogBody providerBody">
          <p>채팅과 에이전트에서 사용할 계정과 기본 모델을 관리합니다.</p>
          <div className="connectionTools">
            <h3>
              연결 목록 <small>{entries.length}</small>
            </h3>
            <span className="grow" />
            <button
              aria-label="상태 새로고침"
              title="상태 새로고침"
              onClick={() => {
                bump((n) => n + 1)
                refresh().catch((e) => fail(message(e)))
              }}
            >
              <RefreshCw />
            </button>
            <button
              className="primary"
              onClick={() => show({ kind: 'codex', id: '', name: '', enabled: true, model: '' })}
            >
              <Plus />
              프로바이더 추가
            </button>
          </div>
          <div className="connections">
            {entries.map((item) => (
              <ConnectionRow
                key={item.id}
                entry={item}
                revision={revision}
                primary={primary === item.id}
                edit={() => show(item)}
                authorize={() => start(item, false)}
              />
            ))}
          </div>
          {error && (
            <div className="error" role="alert">
              {error}
            </div>
          )}
          {notice && (
            <small role="status" className="row">
              <Check />
              {notice}
            </small>
          )}
          <small className="hint">
            기본 프로바이더는 새 프로젝트에 적용됩니다. 기존 프로젝트는 에이전트와 도구에서 변경할
            수 있습니다.
          </small>
        </div>
      )}
    </Modal>
  )
}
