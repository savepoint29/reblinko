import { nativeClient } from './client';
import {toUpstreamNote} from './conversions';
import type { CreateNoteRequest, UpdateNoteRequest } from '../generated';
export interface ListInput {page?:number;size?:number;type?:number;isArchived?:boolean|null;isRecycle?:boolean;searchText?:string;tagId?:number|null;withoutTag?:boolean;withFile?:boolean;withLink?:boolean;hasTodo?:boolean;orderBy?:string;direction?:string;isUseAiQuery?:boolean;isShare?:boolean|null;startDate?:Date|null;endDate?:Date|null}
export async function listNotes(i:ListInput={}) {
 if(i.isUseAiQuery) throw new Error('AI search is deferred');
 const r=await nativeClient().listNoteCards({page:i.page,size:i.size,start_date:i.startDate?.toISOString(),end_date:i.endDate?.toISOString(),is_share:i.isShare??undefined,note_type:i.type===-1 ? undefined:i.type,is_archived:i.isArchived??undefined,is_recycle:i.isRecycle,search_text:i.searchText,tag_id:i.tagId??undefined,without_tag:i.withoutTag,with_file:i.withFile,with_link:i.withLink,has_todo:i.hasTodo,time_order:i.orderBy==='updatedAt'?'updated_at':'created_at',direction:i.direction==='asc'?'asc':'desc'});
 return r.items.map(toUpstreamNote);
}
export async function detail(id:number){return toUpstreamNote(await nativeClient().getNoteDetail(id));}
export interface SaveInput {createdAt?:Date|string|number;updatedAt?:Date|string|number;id?:number;content?:string|null;type?:number;isArchived?:boolean;isRecycle?:boolean;isTop?:boolean;isShare?:boolean;metadata?:Record<string,unknown>|null;references?:number[];attachments?:{id?:number;path:string}[];sortOrder?:number;}
function epochMillis(value:Date|string|number|undefined):number|undefined {
 if(value===undefined) return undefined;
 const millis=value instanceof Date?value.getTime():typeof value==='number'?value:new Date(value).getTime();
 if(!Number.isSafeInteger(millis)||millis < -62135596800000||millis > 253402300799999) throw new Error('Invalid note date');
 return millis;
}
export async function saveNote(i:SaveInput) {
 const c=nativeClient(); const body:UpdateNoteRequest={created_at_millis:epochMillis(i.createdAt),updated_at_millis:epochMillis(i.updatedAt),content:i.content??undefined,note_type:i.type,is_archived:i.isArchived,is_recycle:i.isRecycle,is_top:i.isTop,is_share:i.isShare,metadata:i.metadata,sort_order:i.sortOrder,references:i.references};
 if(i.attachments) body.attachment_paths=i.attachments.map(a=>a.path);
 const n=i.id ? await c.updateNote(i.id,body):await c.createNote({...body,content:i.content??'',note_type:i.type??0} as CreateNoteRequest);
 return {id:n.id,content:n.content,type:n.note_type,isArchived:n.is_archived,isRecycle:n.is_recycle,isTop:n.is_top,isShare:n.is_share,createdAt:new Date(n.created_at_millis),updatedAt:new Date(n.updated_at_millis)};
}
