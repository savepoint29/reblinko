import type { AiModelSelection } from './generated';
/** Validate optional native metadata before it can label generated content. */
export function validAiModelSelection(value: unknown): value is AiModelSelection {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const v = value as Record<string, unknown>;
  const uuid = (x: unknown) => x === null || typeof x === 'string' && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(x);
  const text = (x: unknown, limit: number) => typeof x === 'string' && x.trim().length > 0 && Array.from(x).length <= limit && !/[\u0000-\u001f\u007f-\u009f]/u.test(x);
  const integer = (x: unknown, min: number, max: number): x is number => typeof x === 'number' && Number.isSafeInteger(x) && x >= min && x <= max;
  if (!uuid(v.provider_id) || !uuid(v.model_id) || !text(v.provider_name, 100) || !text(v.model_label, 100) || !text(v.protocol, 100) || !text(v.model, 512) || new TextEncoder().encode(v.model as string).length > 512 || !(v.configuration_revision === null || integer(v.configuration_revision, 1, Number.MAX_SAFE_INTEGER))) return false;
  if (!v.budget || typeof v.budget !== 'object' || Array.isArray(v.budget)) return false;
  const b = v.budget as Record<string, unknown>;
  return integer(b.context_window, 4096, 262144) && integer(b.default_output_tokens, 1, 16384) && integer(b.max_output_tokens, 1, 16384) && b.default_output_tokens <= b.max_output_tokens && b.max_output_tokens < b.context_window;
}
