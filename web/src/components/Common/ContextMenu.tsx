import { useEffect, useRef } from 'react'
import type { ReactNode } from 'react'
import { createPortal } from 'react-dom'

export type MenuItem = {
  key: string
  label: ReactNode
  danger?: boolean
  disabled?: boolean
  onSelect: () => void
}

export function ContextMenu({
  x,
  y,
  items,
  onClose,
  testId,
}: {
  x: number
  y: number
  items: MenuItem[]
  onClose: () => void
  testId?: string
}) {
  const ref = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const close = (event: MouseEvent) => {
      if (!ref.current?.contains(event.target as Node)) onClose()
    }
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('mousedown', close)
    window.addEventListener('keydown', escape)
    return () => {
      window.removeEventListener('mousedown', close)
      window.removeEventListener('keydown', escape)
    }
  }, [onClose])

  const left = Math.max(8, Math.min(x, window.innerWidth - 230))
  const top = Math.max(8, Math.min(y, window.innerHeight - items.length * 38 - 20))

  return createPortal(
    <div
      ref={ref}
      className="upstream-context-menu"
      style={{ left, top }}
      data-testid={testId}
      role="menu"
    >
      {items.map(item => (
        <button
          type="button"
          role="menuitem"
          key={item.key}
          disabled={item.disabled}
          className={item.danger ? 'danger' : ''}
          onClick={() => {
            item.onSelect()
            onClose()
          }}
        >
          {item.label}
        </button>
      ))}
    </div>,
    document.body,
  )
}
