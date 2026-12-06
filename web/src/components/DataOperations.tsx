import { useEffect, useRef, useState } from 'react'
import { client } from '../api'
import type { NotesTransfer, OperationResponse } from '../generated'

export function DataOperations({ superadmin }: { superadmin: boolean }) {
  const [operations, setOperations] = useState<OperationResponse[]>([])
  const [maintenance, setMaintenance] = useState(false)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const mounted = useRef(true)
  useEffect(() => {
    mounted.current = true
    const controller = new AbortController()
    let timer: ReturnType<typeof setTimeout>
    async function poll() {
      try {
        const [response, status] = await Promise.all([client.listOperations(controller.signal), client.getMaintenance(controller.signal)])
        if (!controller.signal.aborted) { setOperations(response.operations); setMaintenance(status.active) }
      } catch { if (!controller.signal.aborted) setError('Could not load data operation status.') }
      if (!controller.signal.aborted) timer = setTimeout(poll, 2000)
    }
    void poll()
    return () => { mounted.current = false; controller.abort(); clearTimeout(timer) }
  }, [])
  async function perform(action: () => Promise<unknown>) {
    setBusy(true); setError('')
    try { await action(); const response = await client.listOperations(); if (mounted.current) setOperations(response.operations) }
    catch { if (mounted.current) setError('Data operation failed. Check the file format, permissions, maintenance status or available disk space.') }
    finally { if (mounted.current) setBusy(false) }
  }
  async function importFile(file?: File) {
    if (!file) return
    await perform(async () => {
      if (file.size > 8 * 1024 * 1024) throw new Error('File too large')
      const transfer = JSON.parse(await file.text()) as NotesTransfer
      if (window.confirm('Import creates new private notes. Original IDs, timestamps, shares, attachments, comments and references are not imported. Continue?')) await client.importNotes(transfer)
    })
  }
  async function download(operation: OperationResponse) {
    await perform(async () => {
      const blob = await client.downloadOperation(operation.id)
      const url = URL.createObjectURL(blob)
      const link = document.createElement('a'); link.href = url
      link.download = `blinko-${operation.id}.${operation.kind === 'backup.create' ? 'zip' : 'json'}`
      document.body.appendChild(link); link.click(); link.remove()
      setTimeout(() => URL.revokeObjectURL(url), 1000)
    })
  }
  return <section className="settings-section data-operations" aria-label="Data operations">
    <div className="settings-heading"><div><strong>Data operations</strong><span>Import, export and instance backup</span></div></div>
    {error && <p role="alert">{error}</p>}
    {maintenance && <p role="status">Maintenance in progress. Writes and attachment-changing jobs are paused until the backup finishes.</p>}
    <p>Notes JSON supports <code>blinko-notes-v1</code> only, up to 1,000 notes / 8 MiB. It preserves content, note type, private state and metadata; hashtags rebuild tags. Attachments, comments, references, original IDs/timestamps, tag appearance and sharing are excluded. Use an instance backup for full data recovery.</p>
    <label>Import notes JSON<input aria-label="Import notes JSON" type="file" accept="application/json,.json" disabled={busy || maintenance} onChange={e => { void importFile(e.target.files?.[0]); e.target.value = '' }} /></label>
    <button disabled={busy || maintenance} onClick={() => perform(() => client.exportNotes())}>Export my notes JSON</button>
    {superadmin && <>
      <p>Instance backup includes the database, all local files and private credentials. Store the archive securely. Restore is performed offline into an empty instance.</p>
      <button disabled={busy || maintenance} onClick={() => perform(async () => { if (window.confirm('Pause writes and attachment-changing jobs to create a full instance backup?')) await client.createBackup() })}>Create instance backup</button>
    </>}
    <ul>{operations.map(operation => <li key={operation.id} data-testid={`operation-${operation.id}`}>
      <strong>{operation.kind}</strong> — {operation.state} ({operation.processed}/{operation.total})
      {operation.error_code && <span role="status"> {operation.error_code}</span>}
      {operation.state === 'succeeded' && operation.artifact && <button disabled={busy} onClick={() => download(operation)}>Download {operation.kind === 'backup.create' ? 'backup' : 'export'}</button>}
      {['pending', 'running'].includes(operation.state) && operation.kind !== 'backup.create' && <button disabled={busy || maintenance} onClick={() => perform(() => client.cancelOperation(operation.id))}>Cancel {operation.kind}</button>}
      {operation.kind === 'import.notes' && operation.state === 'cancelled' && <small>Already imported notes are kept.</small>}
    </li>)}</ul>
  </section>
}
