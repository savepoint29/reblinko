import { IconButton } from '../IconButton'

export function FullScreenButton({
  isFullscreen,
  onClick,
}: {
  isFullscreen: boolean
  onClick: () => void
}) {
  return (
    <IconButton
      tooltip={isFullscreen ? 'Exit fullscreen' : 'Fullscreen'}
      icon={isFullscreen ? 'radix-icons:exit-full-screen' : 'basil:expand-outline'}
      onClick={onClick}
      active={isFullscreen}
    />
  )
}
