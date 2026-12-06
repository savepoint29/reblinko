import type { ReactNode } from 'react'
import { Icon } from '@iconify/react'

export function IconButton({
  tooltip,
  icon,
  onClick,
  children,
  active,
  disabled,
  testId,
}: {
  tooltip: string
  icon: string
  onClick?: () => void
  children?: ReactNode
  active?: boolean
  disabled?: boolean
  testId?: string
}) {
  return (
    <button
      type="button"
      className={'editor-icon-button' + (active ? ' active' : '')}
      title={tooltip}
      aria-label={tooltip}
      onClick={onClick}
      disabled={disabled}
      data-testid={testId}
    >
      <Icon icon={icon} />
      {children}
    </button>
  )
}
