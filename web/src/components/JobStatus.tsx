import { useEffect, useState } from 'react'
import { client } from '../api'
import type { JobStatusResponse } from '../generated'

export function JobStatus() {
  const [status, setStatus] = useState<JobStatusResponse | null>(null)
  const [error, setError] = useState('')
  useEffect(() => {
    const controller = new AbortController()
    let timer: ReturnType<typeof setTimeout>
    async function poll() {
      try {
        const next = await client.getJobStatus(controller.signal)
        if (!controller.signal.aborted) { setStatus(next); setError('') }
      } catch { if (!controller.signal.aborted) setError('Could not load worker status. Check your administrator access and retry.') }
      if (!controller.signal.aborted) timer = setTimeout(poll, 5000)
    }
    void poll()
    return () => { controller.abort(); clearTimeout(timer) }
  }, [])
  return <section className="settings-section" aria-label="Worker jobs">
    <div className="settings-heading"><div><strong>Worker jobs</strong><span>Instance task status</span></div></div>
    <p>Failed tasks retry automatically within their attempt limit. Dead tasks need operator investigation; repeating an external action may deliver it again.</p>
    {error && <p role="alert">{error}</p>}
    {!status && !error && <p role="status">Loading worker status…</p>}
    {status && <><p role="status">{['pending', 'running', 'succeeded', 'failed', 'dead'].map(state => `${state}: ${status.counts[state] ?? 0}`).join(' · ')}</p>
      <details><summary>Latest {status.recent.length} tasks</summary><ul>{status.recent.map(job => <li key={job.id}>#{job.id} {job.kind} — {job.state} (attempts: {job.attempts})</li>)}</ul></details></>}
  </section>
}
