import { nativeClient } from './client';
import type { NotesTransfer, NotesTransferV2, ImportPreviewResponse, OperationResponse } from '../generated';
export const MAX_TRANSFER_BYTES = 8 * 1024 * 1024;
export function parseNotesTransfer(raw: string): NotesTransfer | NotesTransferV2 {
  if (new TextEncoder().encode(raw).length > MAX_TRANSFER_BYTES) throw new Error('Notes JSON exceeds 8 MiB');
  let input: unknown;
  try { input = JSON.parse(raw); } catch { throw new Error('Invalid notes JSON'); }
  if (!input || typeof input !== 'object' || Array.isArray(input)) throw new Error('Expected blinko-notes-v1 JSON');
  const data = input as Record<string, unknown>;
  const v2 = data.format === 'blinko-notes-v2';
  if ((!v2 && data.format !== 'blinko-notes-v1') || !Array.isArray(data.notes) || !data.notes.length || data.notes.length > 1000 || Object.keys(data).some(key => !(v2 ? ['format','version','source_namespace','notes'] : ['format','notes']).includes(key))) throw new Error('Expected blinko-notes-v1 or v2 with 1–1,000 notes');
  if (v2 && (data.version !== 2 || typeof data.source_namespace !== 'string' || !data.source_namespace.length || data.source_namespace.length > 256)) throw new Error('Invalid v2 version or namespace');
  const identities = new Set<string>();
  const fields = ['content','type','is_archived','is_recycle','is_top','is_reviewed','metadata','sort_order'];
  if (v2) fields.push('source_id','source_namespace','created_at','updated_at');
  for (const value of data.notes) {
    if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('Invalid imported note');
    const note = value as Record<string, unknown>;
    if (Object.keys(note).some(key => !fields.includes(key)) || typeof note.content !== 'string' || new TextEncoder().encode(note.content).length > 1048576 || ![-1,0,1,2].includes(note.type as number)) throw new Error('Invalid imported note fields, content or type');
    if (v2) {
      const namespace = note.source_namespace ?? data.source_namespace;
      if (typeof note.source_id !== 'string' || !note.source_id.length || note.source_id.length > 256 || typeof namespace !== 'string' || !namespace.length || namespace.length > 256) throw new Error('Invalid source identity');
      const identity = JSON.stringify([namespace,note.source_id]);
      if (identities.has(identity)) throw new Error('Duplicate source identity');
      identities.add(identity);
      for (const key of ['created_at','updated_at']) {
        if (typeof note[key] !== 'string' || !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{1,6})?(Z|[+-]\d{2}:\d{2})$/.test(note[key] as string)) throw new Error('Invalid original timestamp');
        const millis = Date.parse(note[key] as string);
        if (!Number.isFinite(millis) || millis < -62135596800000 || millis > 253402300799999) throw new Error('Original timestamp outside UTC years 0001..9999');
      }
    }
    if (['is_archived','is_recycle','is_top','is_reviewed'].some(key => key in note && typeof note[key] !== 'boolean')) throw new Error('Imported note flags must be booleans');
    if ('sort_order' in note && (!Number.isInteger(note.sort_order) || Number(note.sort_order) < -2147483648 || Number(note.sort_order) > 2147483647)) throw new Error('Invalid imported note sort order');
  }
  return data as unknown as NotesTransfer | NotesTransferV2;
}
export function operationDownloadName(operation: OperationResponse): string {
  if (operation.state !== 'succeeded' || !operation.artifact || !(['backup.create','export.notes'].includes(operation.kind) || (operation.kind === 'import.notes' && typeof operation.artifact.name === 'string'))) throw new Error('Operation has no completed download');
  const extension=typeof operation.artifact.name==='string' ? operation.artifact.name.split('.').pop() : undefined;
  return `blinko-${operation.id}.${extension && ['json','md','zip'].includes(extension) ? extension : operation.kind === 'backup.create' ? 'zip' : 'json'}`;
}
export async function downloadDataOperation(operation: OperationResponse): Promise<void> {
  const filename = operationDownloadName(operation);
  const blob = await nativeClient().downloadOperation(operation.id);
  if (!blob.size) throw new Error('Downloaded archive is empty');
  const url = URL.createObjectURL(blob);
  try {
    const link = document.createElement('a'); link.href = url; link.download = filename;
    document.body.appendChild(link); link.click(); link.remove();
  } finally { setTimeout(() => URL.revokeObjectURL(url), 1000); }
}

export async function preflightNotesFile(file: File): Promise<ImportPreviewResponse> {
  const name=file.name.toLowerCase();
  const format=name.endsWith('.json')?'json':name.endsWith('.md')||name.endsWith('.markdown')?'markdown':name.endsWith('.zip')?'zip':null;
  if (!format) throw new Error('Choose notes JSON, Markdown or ZIP');
  const limit=format==='zip'?128*1024*1024:MAX_TRANSFER_BYTES;
  if (file.size>limit) throw new Error(format==='zip'?'ZIP exceeds compressed 128 MiB':'Notes file exceeds 8 MiB');
  if(format==='json') parseNotesTransfer(await file.text());
  return nativeClient().preflightTransfer({format,filename:file.name},file);
}
