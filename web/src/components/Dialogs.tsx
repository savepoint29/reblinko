import { FormEvent, ReactNode } from 'react'
import { Icon } from '@iconify/react'

export function Modal({
  title, children, onClose, wide,
}: { title: string; children: ReactNode; onClose: () => void; wide?: boolean }) {
  return (
    <div className="modal-backdrop" onMouseDown={event => event.target === event.currentTarget && onClose()}>
      <section className={'modal-panel' + (wide ? ' wide' : '')}>
        <header><strong>{title}</strong><button onClick={onClose}><Icon icon="ph:x-bold" /></button></header>
        <div className="modal-body">{children}</div>
      </section>
    </div>
  )
}

export function InlineSubmit({
  value, onChange, onSubmit, placeholder, button = 'Add',
}: {
  value: string
  onChange: (value: string) => void
  onSubmit: () => void
  placeholder: string
  button?: string
}) {
  function submit(event: FormEvent) {
    event.preventDefault()
    onSubmit()
  }
  return (
    <form className="inline-submit" onSubmit={submit}>
      <input value={value} onChange={e => onChange(e.target.value)} placeholder={placeholder} />
      <button className="primary-action" type="submit">{button}</button>
    </form>
  )
}
