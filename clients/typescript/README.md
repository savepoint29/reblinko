# Native API client

`src/generated.ts` is generated from the native OpenAPI document. `src/ai-stream.ts`
exports the normalized, validated `AiStreamEvent` union and `consumeAiStream`.
The browser uses this same implementation. No provider wire events are exposed.

```ts
import { BlinkoClient } from './src/generated'
import { consumeAiStream } from './src/ai-stream'

const client = new BlinkoClient('', token)
const controller = new AbortController()
const response = await client.streamAiChat({ messages: [{ role: 'user', content: 'Hello' }] }, controller.signal)
await consumeAiStream(response, event => {
  if (event.type === 'delta') console.log(event.data.text)
})
// Abort the controller while streaming to cancel the owned request.
```

Use `setToken` to update the bearer token. Writing and summary also
accept AbortSignal; `testAiProvider(signal)` tests saved administrator configuration.
The consumer requires start then exactly one terminal done/error, validates UTF-8
and event payloads, bounds frame buffering and cancels/releases the reader on exit.
