import { useEffect, useRef, useState } from 'react'
import { client } from '../api'
import type { McpRemoteTool, McpServerResponse, McpServersResponse } from '../generated'

export function McpClientSettings() {
  const [data, setData] = useState<McpServersResponse | null>(null)
  const [selected, setSelected] = useState<McpServerResponse | null>(null)
  const [name, setName] = useState('')
  const [url, setUrl] = useState('')
  const [token, setToken] = useState('')
  const [clearToken, setClearToken] = useState(false)
  const [enabled, setEnabled] = useState(true)
  const [tools, setTools] = useState<McpRemoteTool[]>([])
  const [approved, setApproved] = useState<string[]>([])
  const [tool, setTool] = useState('')
  const [argumentsText, setArgumentsText] = useState('{}')
  const [prompt, setPrompt] = useState('')
  const [result, setResult] = useState('')
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [audit, setAudit] = useState<unknown[]>([])
  const active = useRef<{ id: string; controller: AbortController } | null>(null)
  const mounted = useRef(true)
  const refresh = async (signal?: AbortSignal) => {
    const [servers, history] = await Promise.all([client.listMcpServers(signal), client.getMcpAudit(signal)])
    if (mounted.current) { setData(servers); setAudit(history.entries) }
  }
  useEffect(() => {
    mounted.current = true
    const controller = new AbortController()
    refresh(controller.signal).catch(() => { if (!controller.signal.aborted) setError('Could not load remote MCP connections.') })
    return () => {
      mounted.current = false; controller.abort()
      const run = active.current
      if (run) { void client.cancelMcpRun(run.id).catch(() => {}); run.controller.abort() }
    }
  }, [])
  function edit(server: McpServerResponse | null) {
    setSelected(server); setName(server?.name ?? ''); setUrl(server?.url ?? '')
    setEnabled(server?.enabled ?? true); setToken(''); setClearToken(false)
    setTools([]); setApproved([]); setTool(''); setResult(''); setError('')
  }
  async function perform(action: () => Promise<void>) {
    setBusy(true); setError('')
    try { await action() } catch { if (mounted.current) setError('Request failed. Check the approved origin, permissions and server connection. A timed-out write may already have completed; inspect the remote result before retrying.') }
    finally { if (mounted.current) setBusy(false) }
  }
  async function execute(ai: boolean) {
    if (!selected || (ai ? approved.length === 0 : !approved.includes(tool))) return
    const run = { id: crypto.randomUUID(), controller: new AbortController() }
    active.current = run
    await perform(async () => {
      try {
        const response = ai
          ? await client.runMcpTools(selected.id, { run_id: run.id, prompt, approved_tools: approved }, run.controller.signal)
          : await client.callMcpTool(selected.id, { run_id: run.id, tool, arguments: JSON.parse(argumentsText), approved: true }, run.controller.signal)
        if (mounted.current) setResult(JSON.stringify(response, null, 2))
      } finally { active.current = null; await refresh().catch(() => {}) }
    })
  }
  async function stop() {
    const run = active.current
    if (!run) return
    try { await client.cancelMcpRun(run.id); run.controller.abort(); setResult('Cancelled. Remote writes may already have completed; check before retrying.') }
    catch { setError('Cancellation could not be confirmed. The run may have ended; refresh its audit record.') }
  }
  return <section className="settings-section remote-mcp-settings" aria-label="Remote MCP client">
    <div className="settings-heading"><div><strong>Remote MCP client</strong><span>Connect tools to your configured AI provider</span></div></div>
    {error && <p role="alert">{error}</p>}
    {data?.allowed_origins.length === 0 && <p>Remote connections are disabled until an administrator configures approved origins.</p>}
    {data && <p className="muted">Approved origins: {data.allowed_origins.join(', ') || 'None'}</p>}
    <div>{data?.servers.map(server => <button key={server.id} disabled={busy} onClick={() => edit(server)}>{server.name}{server.enabled ? '' : ' (disabled)'}</button>)}<button disabled={busy} onClick={() => edit(null)}>New connection</button></div>
    <label>Connection name<input aria-label="Remote MCP name" value={name} disabled={busy} onChange={e => setName(e.target.value)} maxLength={100} /></label>
    <label>Streamable HTTP URL<input aria-label="Remote MCP URL" value={url} disabled={busy} onChange={e => setUrl(e.target.value)} placeholder="https://approved.example/mcp" /></label>
    <label>Bearer token<input aria-label="Remote MCP token" type="password" autoComplete="new-password" value={token} disabled={busy} onChange={e => setToken(e.target.value)} placeholder={selected?.has_token ? 'Saved token retained when blank' : 'Optional private credential'} /></label>
    {selected?.has_token && <label><input type="checkbox" disabled={busy} checked={clearToken} onChange={e => setClearToken(e.target.checked)} />Clear saved token</label>}
    <label><input type="checkbox" disabled={busy} checked={enabled} onChange={e => setEnabled(e.target.checked)} />Enabled</label>
    <button disabled={busy || !name.trim() || !url.trim() || !data?.allowed_origins.length} onClick={() => perform(async () => {
      const body = { name, url, enabled, token: clearToken ? '' : token || null }
      const server = selected ? await client.updateMcpServer(selected.id, body) : await client.createMcpServer(body)
      if (mounted.current) edit(server)
      await refresh()
    })}>Save connection</button>
    {selected && <>
      <button disabled={busy} onClick={() => perform(async () => { const response = await client.discoverMcpTools(selected.id); if (mounted.current) { setTools(response.tools); setApproved([]); setTool(response.tools[0]?.name ?? '') } })}>Test connection and discover tools</button>
      <button disabled={busy} onClick={() => perform(async () => { if (window.confirm('Delete this connection and its saved credential?')) { await client.deleteMcpServer(selected.id); if (mounted.current) edit(null); await refresh() } })}>Delete connection</button>
      {tools.length > 0 && <>
        <p>Approve only tools you trust. Any approved tool may write or delete remote data. AI can use the selected tools up to four times per run. Tool output is untrusted.</p>
        {tools.map(item => <label key={item.name}><input type="checkbox" disabled={busy} checked={approved.includes(item.name)} onChange={e => setApproved(previous => e.target.checked ? [...previous, item.name] : previous.filter(name => name !== item.name))} />Approve {item.name}<small>{item.description}</small></label>)}
        <label>Tool<select aria-label="Remote tool" disabled={busy} value={tool} onChange={e => setTool(e.target.value)}>{tools.map(item => <option key={item.name}>{item.name}</option>)}</select></label>
        <pre className="muted">{JSON.stringify(tools.find(item => item.name === tool)?.input_schema, null, 2)}</pre>
        <label>JSON arguments<textarea aria-label="Remote tool arguments" value={argumentsText} disabled={busy} onChange={e => setArgumentsText(e.target.value)} /></label>
        <button disabled={busy || !approved.includes(tool)} onClick={() => execute(false)}>Run approved tool</button>
        <label>AI task<textarea aria-label="MCP AI prompt" value={prompt} disabled={busy} onChange={e => setPrompt(e.target.value)} maxLength={16000} /></label>
        <button disabled={busy || !prompt.trim() || approved.length === 0} onClick={() => execute(true)}>Run AI with approved tools</button>
      </>}
    </>}
    {busy && active.current && <button onClick={stop}>Cancel remote run</button>}
    {result && <pre role="status">{result}</pre>}
    {data?.legacy_import_available && <button disabled={busy} onClick={() => perform(async () => { if (window.confirm('Claim supported legacy global connections into your private account? Unsupported entries will be preserved.')) { const report = await client.importLegacyMcpServers(); if (mounted.current) setResult(JSON.stringify(report, null, 2)); await refresh() } })}>Import supported legacy connections</button>}
    <details><summary>Recent remote call audit</summary><button disabled={busy} onClick={() => perform(() => refresh())}>Refresh audit</button><pre>{JSON.stringify(audit, null, 2)}</pre></details>
  </section>
}
