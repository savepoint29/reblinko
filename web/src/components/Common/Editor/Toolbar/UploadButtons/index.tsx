import { useRef } from 'react'
import { IconButton } from '../IconButton'

export function UploadButtons({
  onFileUpload,
  disabled,
}: {
  onFileUpload: (files: File[]) => void
  disabled?: boolean
}) {
  const inputRef = useRef<HTMLInputElement>(null)
  return (
    <>
      <IconButton
        tooltip="Upload file"
        icon="mage:file-upload"
        onClick={() => inputRef.current?.click()}
        disabled={disabled}
        testId="editor-upload-button"
      />
      <input
        ref={inputRef}
        className="editor-hidden-file-input"
        data-testid="editor-file-input"
        type="file"
        multiple
        onChange={event => {
          const files = Array.from(event.target.files ?? [])
          if (files.length) onFileUpload(files)
          event.currentTarget.value = ''
        }}
      />
    </>
  )
}
