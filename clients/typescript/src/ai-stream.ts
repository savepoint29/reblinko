import { validAiModelSelection } from './ai-model-selection'
import type { AiStartEvent, AiTextEvent, AiUsageEvent, AiDoneEvent, AiErrorEvent } from './generated'
export type AiStreamEvent =
  | { type: 'start'; data: AiStartEvent }
  | { type: 'delta' | 'reasoning'; data: AiTextEvent }
  | { type: 'usage'; data: AiUsageEvent }
  | { type: 'done'; data: AiDoneEvent }
  | { type: 'error'; data: AiErrorEvent }
const LIMIT = 1024 * 1024
function normalized(name: string, raw: string): AiStreamEvent {
  let data: unknown
  try { data = JSON.parse(raw) } catch { throw new Error('Invalid AI stream event') }
  if (!data || typeof data !== 'object' || Array.isArray(data)) throw new Error('Invalid AI stream event')
  const value = data as Record<string, unknown>
  const count = (v: unknown) => v === null || (typeof v === 'number' && Number.isInteger(v) && v >= 0)
  const valid = name === 'start' ? typeof value.request_id === 'string' && (value.selection == null || validAiModelSelection(value.selection))
    : name === 'delta' || name === 'reasoning' ? typeof value.text === 'string'
    : name === 'usage' ? ['input_tokens', 'output_tokens', 'total_tokens'].every(key => count(value[key]))
    : name === 'done' ? ['stop', 'length', 'content_filter', 'other'].includes(String(value.finish_reason))
    : name === 'error' ? typeof value.code === 'string' && typeof value.message === 'string' && count(value.retry_after_ms)
    : false
  if (!valid) throw new Error('Invalid AI stream event')
  return { type: name, data } as AiStreamEvent
}
/** Consume only the native contract, and close the owned body on every exit. */
export async function consumeAiStream(response: Response, onEvent: (event: AiStreamEvent) => void): Promise<void> {
  return consumeAiFrames(response, normalized, onEvent)
}
/** Shared bounded frame parser. Contract-specific normalizers must validate all payloads. */
export async function consumeAiFrames<T extends { type: string }>(response: Response, normalize: (name: string, raw: string) => T, onEvent: (event: T) => void, options?: { maxFrameBytes: number }): Promise<void> {
  const limit = options?.maxFrameBytes ?? LIMIT
  const size = options ? (value: string) => new TextEncoder().encode(value).length : (value: string) => value.length
  if (!response.body || !response.headers.get('content-type')?.includes('text/event-stream')) {
    await response.body?.cancel()
    throw new Error('Invalid AI stream response')
  }
  const reader = response.body.getReader()
  const decoder = new TextDecoder('utf-8', { fatal: true })
  let buffer = '', name = '', data: string[] = [], frameSize = 0, pendingBytes = 0
  let started = false, terminal = false
  function line(value: string, endingBytes: number) {
    frameSize += size(value) + (options ? endingBytes : 1)
    if (frameSize > limit) throw new Error('AI stream event exceeded the size limit')
    if (value === '') {
      if (data.length) {
        const event = normalize(name, data.join('\n'))
        if (!started && event.type !== 'start' || started && event.type === 'start') throw new Error('Invalid AI stream order')
        started = true
        onEvent(event)
        if (event.type === 'error') throw new Error((event as unknown as { data: { message: string } }).data.message)
        terminal = event.type === 'done'
      }
      name = ''; data = []; frameSize = 0
    } else if (value.startsWith('event:')) name = value.slice(6).trimStart()
    else if (value === 'data' || value.startsWith('data:')) data.push(value.slice(5).replace(/^ /, ''))
  }
  function drain(eof: boolean) {
    while (!terminal) {
      const ending = /\r\n|\r|\n/.exec(buffer)
      if (!ending || !eof && ending[0] === '\r' && ending.index === buffer.length - 1) break
      const consumed = ending.index + ending[0].length
      if (options) pendingBytes -= size(buffer.slice(0, consumed))
      line(buffer.slice(0, ending.index), ending[0].length)
      buffer = buffer.slice(consumed)
    }
    if ((options ? pendingBytes : buffer.length) + frameSize > limit && !terminal) throw new Error('AI stream event exceeded the size limit')
  }
  try {
    while (!terminal) {
      const chunk = await reader.read()
      if (options) pendingBytes += chunk.value?.byteLength ?? 0
      buffer += decoder.decode(chunk.value, { stream: !chunk.done })
      drain(chunk.done)
      if (chunk.done && !terminal) throw new Error('AI response ended before completion')
    }
  } finally {
    await reader.cancel().catch(() => undefined)
    reader.releaseLock()
  }
}
