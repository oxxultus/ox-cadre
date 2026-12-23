import { createContext, useContext, useState } from 'react'
import { Check, Monitor, Moon, Sun, RotateCcw } from 'lucide-react'
import { shapes, finishes } from '../desktop/icons.json'
import { type Appearance, message } from './api'
import { Modal } from './settings'

export const IconContext = createContext('stack-D1')
const source = (icon: string) => './icons/' + icon + '.png'
export function Mark() {
  return <img className="mark" alt="" draggable={false} src={source(useContext(IconContext))} />
}
const themes = [
  ['system', '시스템', Monitor],
  ['light', '라이트', Sun],
  ['dark', '다크', Moon],
] as const
const tones = [
  ['D', '다크'],
  ['L', '라이트'],
] as const

export function AppearanceSettings({
  value,
  update,
  close,
}: {
  value: Appearance
  update: (v: Appearance) => void
  close: () => void
}) {
  const [error, fail] = useState('')
  const [shape, finish] = value.icon.split('-')
  const choose = async (patch: Partial<Appearance>) => {
    try {
      update(await window.cadre.appearance({ ...value, ...patch }))
      fail('')
    } catch (e) {
      fail(message(e))
    }
  }
  return (
    <Modal title="모양 및 아이콘" close={close}>
      <div className="dialogBody appearance">
        <div className="themeRow">
          <h3>화면 테마</h3>
          <div className="themePicker" role="group" aria-label="화면 테마">
            {themes.map(([id, label, Symbol]) => (
              <button
                key={id}
                aria-pressed={value.theme === id}
                onClick={() => choose({ theme: id })}
              >
                <Symbol />
                {label}
              </button>
            ))}
          </div>
        </div>
        <div className="shapeRow">
          <h3>앱 아이콘</h3>
          <button onClick={() => choose({ icon: 'stack-D1' })} disabled={value.icon === 'stack-D1'}>
            <RotateCcw />
            기본 아이콘
          </button>
        </div>
        <div className="shapePicker" role="group" aria-label="아이콘 모양">
          {Object.entries(shapes).map(([id, name]) => (
            <button
              key={id}
              aria-pressed={shape === id}
              onClick={() => choose({ icon: id + '-' + finish })}
            >
              <img alt="" src={source(id + '-' + finish)} />
              {name}
            </button>
          ))}
        </div>
        {tones.map(([tone, title]) => (
          <fieldset className="finishPicker" key={tone}>
            <legend>{title}</legend>
            {finishes.map((name, i) => {
              const id = shape + '-' + tone + (i + 1)
              return (
                <label key={id}>
                  <input
                    type="radio"
                    name="icon"
                    value={id}
                    aria-label={title + ' ' + name}
                    checked={value.icon === id}
                    onChange={() => choose({ icon: id })}
                  />
                  <img src={source(id)} alt="" draggable={false} />
                  <span>{name}</span>
                  {value.icon === id && <Check />}
                </label>
              )
            })}
          </fieldset>
        ))}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
        <p className="hint">
          앱과 실행 중인 Dock에 바로 적용됩니다. Finder에는 스택 다크 티타늄이 표시됩니다.
        </p>
      </div>
    </Modal>
  )
}
