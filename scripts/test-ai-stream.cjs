// Run after tsc emits web/src/ai-stream.ts and web/src/generated.ts to a temporary directory.
const assert = require('node:assert/strict')
const path = require('node:path')
const { consumeAiStream } = require(path.resolve(process.argv[2], 'ai-stream.js'))
const { BlinkoClient, BlinkoApiError } = require(path.resolve(process.argv[2], 'generated.js'))
const start = 'event: start\ndata: {"request_id":"trace"}\n\n'
const done = 'event: done\ndata: {"finish_reason":"stop"}\n\n'
function response(text, bytewise = false) {
  const bytes = new TextEncoder().encode(text)
  let index = 0, cancelled = false
  const body = new ReadableStream({ pull(controller) {
    if (index === bytes.length) return controller.close()
    const size = bytewise ? 1 : bytes.length
    controller.enqueue(bytes.slice(index, index + size)); index += Math.min(size, bytes.length - index)
  }, cancel() { cancelled = true } })
  return { response: new Response(body, { headers: { 'content-type': 'text/event-stream' } }), cancelled: () => cancelled }
}
async function main() {
  const payload = start + 'event: delta\ndata: {\ndata: "text":"你好"}\n\n' + 'event: usage\ndata: {"input_tokens":0,"output_tokens":null,"total_tokens":null}\n\n' + done
  for (const text of [payload, payload.replaceAll('\n', '\r\n'), payload.replaceAll('\n', '\r')]) {
    const received = []; const fixture = response(text, true)
    await consumeAiStream(fixture.response, event => received.push(event))
    assert.deepEqual(received.map(event => event.type), ['start', 'delta', 'usage', 'done'])
    assert.equal(received[1].data.text, '你好'); assert.equal(received[2].data.input_tokens, 0)
  }
  for (const text of [start, done, start + start + done, start + 'event: delta\ndata: raw-secret\n\n', start + 'event: usage\ndata: {"input_tokens":-1}\n\n', start + 'x'.repeat(1024 * 1024 + 1)]) {
    const fixture = response(text)
    await assert.rejects(() => consumeAiStream(fixture.response, () => {}))
  }
  await assert.rejects(() => consumeAiStream(response(start + 'event: error\ndata: {"code":"timeout","message":"safe timeout","retry_after_ms":null}\n\n').response, () => {}), /safe timeout/)
  let calls = 0
  const fixture = response(start + done + 'event: delta\ndata: {"text":"late"}\n\n')
  await consumeAiStream(fixture.response, () => calls++)
  assert.equal(calls, 2)
  let cancelled = false
  const failing = new Response(new ReadableStream({ start(controller) { controller.enqueue(new TextEncoder().encode(start)); }, cancel() { cancelled = true } }), { headers: { 'content-type': 'text/event-stream' } })
  await assert.rejects(() => consumeAiStream(failing, () => { throw new Error('callback failed') }), /callback failed/)
  assert.equal(cancelled, true)
  let init; const controller = new AbortController()
  global.fetch = async (_, options) => { init = options; return response(start + done).response }
  const client = new BlinkoClient('https://example.invalid', 'token')
  const raw = await client.streamAiWrite({ action: 'rewrite', text: 'source' }, controller.signal)
  assert.equal(raw.bodyUsed, false); assert.equal(init.signal, controller.signal); assert.equal(init.headers.get('authorization'), 'Bearer token')
  global.fetch = async (_, options) => { init = options; return new Response(JSON.stringify({ text: 'summary', usage: null, finish_reason: 'stop' }), { headers: { 'content-type': 'application/json' } }) }
  assert.equal((await client.summarizeAi({ text: 'source' }, controller.signal)).text, 'summary'); assert.equal(init.signal, controller.signal)
  global.fetch = async () => new Response(JSON.stringify({ error: 'safe provider error' }), { status: 429, headers: { 'content-type': 'application/json' } })
  await assert.rejects(() => client.getAiConfig(), error => error instanceof BlinkoApiError && error.status === 429 && error.message === 'safe provider error')
  console.log('AI SSE/client checks passed: UTF-8/newlines/multiline, terminal ordering, invalid/oversized frames, failure cleanup, cancellable writing/summary')
}
main().catch(error => { console.error(error); process.exit(1) })
