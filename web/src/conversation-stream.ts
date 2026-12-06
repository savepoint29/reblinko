import { validAiModelSelection } from '../../clients/typescript/src/ai-model-selection';
import { consumeAiFrames } from '../../clients/typescript/src/ai-stream';
import type { AiRunStartEvent, AiRunDoneEvent, AiRunSourcesEvent, AiRunContextEvent, AiTextEvent, AiUsageEvent, AiErrorEvent, AiRunStageEvent } from './generated';
export type ConversationStreamEvent = {
  type: 'start';
  data: AiRunStartEvent;
} | {
  type: 'done';
  data: AiRunDoneEvent;
} | {
  type: 'sources';
  data: AiRunSourcesEvent;
} | {
  type: 'context';
  data: AiRunContextEvent;
} | {
  type: 'delta' | 'reasoning';
  data: AiTextEvent;
} | {
  type: 'usage';
  data: AiUsageEvent;
} | {
  type: 'error';
  data: AiErrorEvent;
} | {
  type: 'stage';
  data: AiRunStageEvent;
};
function normalize(name: string, raw: string): ConversationStreamEvent {
  const v: unknown = JSON.parse(raw);
  if (!v || typeof v !== 'object' || Array.isArray(v)) throw Error('Invalid AI conversation event');
  const d = v as Record<string, unknown>;
  const count = (x: unknown) => x === null || typeof x === 'number' && Number.isSafeInteger(x) && x >= 0;
  const valid = name === 'start' ? ['request_id', 'run_id', 'conversation_id', 'message_id'].every(k => typeof d[k] === 'string') && (d.selection == null || validAiModelSelection(d.selection)) : name === 'delta' || name === 'reasoning' ? typeof d.text === 'string' : name === 'context' ? typeof d.trimmed === 'boolean' : name === 'stage' ? typeof d.stage === 'string' : name === 'usage' ? ['input_tokens', 'output_tokens', 'total_tokens'].every(k => count(d[k])) : name === 'error' ? typeof d.code === 'string' && typeof d.message === 'string' && count(d.retry_after_ms) : name === 'done' ? ['completed', 'failed', 'cancelled', 'interrupted'].includes(String(d.status)) && (d.finish_reason === null || ['stop', 'length', 'content_filter', 'other'].includes(String(d.finish_reason))) : name === 'sources' ? Array.isArray(d.sources) && d.sources.length <= 8 && d.sources.every(s => s && Number.isSafeInteger(s.note_id) && s.note_id > 0 && Number.isSafeInteger(s.chunk_index) && s.chunk_index >= 0 && s.citation === `N${s.note_id}:C${s.chunk_index}` && typeof s.content === 'string' && new TextEncoder().encode(s.content).length <= 16384 && typeof s.distance === 'number' && Number.isFinite(s.distance)) : false;
  if (!valid) throw Error('Invalid AI conversation event');
  return {
    type: name,
    data: d
  } as unknown as ConversationStreamEvent;
}
export function consumeConversationStream(response: Response, onEvent: (e: ConversationStreamEvent) => void): Promise<void> {
  return consumeAiFrames(response, normalize, onEvent);
}
