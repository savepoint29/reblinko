import { Icon } from '@iconify/react'

export function SendButton({
  canSend,
  isSendLoading,
  onSend,
}: {
  canSend: boolean
  isSendLoading?: boolean
  onSend: () => void
}) {
  return (
    <button
      type="button"
      className="upstream-send-button"
      onClick={onSend}
      disabled={!canSend || isSendLoading}
      data-testid="editor-send"
      title="Send"
    >
      <Icon icon={isSendLoading ? 'eos-icons:three-dots-loading' : 'solar:plain-2-bold'} />
    </button>
  )
}
