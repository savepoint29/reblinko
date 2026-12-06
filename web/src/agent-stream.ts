import { consumeAiFrames } from '../../clients/typescript/src/ai-stream';
import { validAiModelSelection } from '../../clients/typescript/src/ai-model-selection';
import type { AgentStep, AgentPhaseEvent, AiRunStartEvent, AiRunDoneEvent, AiTextEvent, AiUsageEvent, AgentErrorEvent, AiRunContextEvent } from './generated';
export type AgentStreamEvent =
 | { type:'start';data:AiRunStartEvent }
 | { type:'done';data:AiRunDoneEvent }
 | { type:'delta'|'reasoning';data:AiTextEvent }
 | { type:'usage';data:AiUsageEvent }
 | { type:'context';data:AiRunContextEvent }
 | { type:'error';data:AgentErrorEvent }
 | { type:'agent_phase';data:AgentPhaseEvent }
 | { type:'tool_proposed'|'approval_required'|'question_required'|'tool_started'|'tool_result';data:AgentStep };
const encoder=new TextEncoder();
const object=(v:unknown):v is Record<string,unknown>=>!!v&&typeof v==='object'&&!Array.isArray(v);
const count=(v:unknown,min=0,max=Number.MAX_SAFE_INTEGER)=>typeof v==='number'&&Number.isSafeInteger(v)&&v>=min&&v<=max;
const text=(v:unknown,max:number)=>typeof v==='string'&&encoder.encode(v).length<=max;
const identifier=(v:unknown)=>text(v,128)&&(v as string).length>0;
const hash=(v:unknown)=>typeof v==='string'&&/^[a-f0-9]{64}$/.test(v);
const states=['proposed','awaiting_approval','awaiting_answer','answered','approved','executing','succeeded','failed','denied','outcome_unknown','cancelled'];
const phases=['preparing','model','awaiting_approval','awaiting_answer','tool','finished'];
function validStep(v:Record<string,unknown>):boolean {
 if(!identifier(v.id)||!identifier(v.run_id)||!count(v.sequence,1,8)||!count(v.round,1,6)||!identifier(v.call_id)||!identifier(v.alias)||!text(v.name,256)||!(v.name as string).length||!count(v.version)||!states.includes(String(v.state))||!object(v.arguments)||encoder.encode(JSON.stringify(v.arguments)).length>16384||!object(v.source)||typeof v.approval_expires_at!=='string'||!Number.isFinite(Date.parse(v.approval_expires_at)))return false;
 const source=v.source;
 if(source.kind==='builtin') {
  const tools:Record<string,{alias:string,effect:string}>={'notes.summarize_range':{alias:'notes_summarize_range',effect:'read'},'notes.stats':{alias:'notes_stats',effect:'read'},'interaction.ask_user':{alias:'interaction_ask_user',effect:'ask_user'},'notes.search':{alias:'notes_search',effect:'read'},'notes.get':{alias:'notes_get',effect:'read'},'notes.create':{alias:'notes_create',effect:'confirm_local_write'},'notes.update_content':{alias:'notes_update_content',effect:'confirm_local_write'}};
  const tool=tools[String(v.name)];if(!tool||v.alias!==tool.alias||v.effect!==tool.effect)return false;
 } else if(source.kind==='remote') {
  if(!text(source.server_name,100)||!(source.server_name as string).length||!text(source.server_url,2048)||!(source.server_url as string).length||!count(source.server_id,1)||!count(source.revision,1)||!hash(source.fingerprint)||v.effect!=='confirm_remote'||!/^remote_\d+$/.test(String(v.alias)))return false;
 }else return false;
 if(v.target_snapshot!=null) {
  const t=v.target_snapshot;if(!object(t)||!count(t.note_id,1)||!text(t.content,12288)||!hash(t.content_hash)||!count(t.updated_at_millis))return false;
 }
 if(v.result!=null) {
  const r=v.result;if(!object(r)||!text(r.content,65536)||typeof r.is_error!=='boolean'||!['known','unknown'].includes(String(r.certainty))||!Array.isArray(r.source_note_ids)||r.source_note_ids.length>(v.name==='notes.summarize_range'?1000:10)||!r.source_note_ids.every(id=>count(id,1)))return false;
  if(v.state==='succeeded'&&(r.is_error||r.certainty!=='known'))return false;
  if(v.state==='outcome_unknown'&&r.certainty!=='unknown')return false;
 }
 if(['answered','succeeded','failed','denied','outcome_unknown'].includes(String(v.state))&&!object(v.result))return false;
 return v.error==null||text(v.error,2048);
}
function normalize(type:string,raw:string):AgentStreamEvent {
 let data:unknown;try {data=JSON.parse(raw)}catch{throw new Error('Invalid Agent event')}
 if(!object(data))throw new Error('Invalid Agent event');
 let valid=false;
 if(type==='start')valid=['request_id','run_id','conversation_id','message_id'].every(k=>identifier(data[k]))&&(data.selection==null||validAiModelSelection(data.selection));
 else if(type==='done')valid=['completed','failed','cancelled','interrupted'].includes(String(data.status))&&(data.finish_reason==null||['stop','length','content_filter','other'].includes(String(data.finish_reason)));
 else if(type==='delta'||type==='reasoning')valid=typeof data.text==='string';
 else if(type==='usage')valid=['input_tokens','output_tokens','total_tokens'].every(k=>data[k]===null||count(data[k]));
 else if(type==='context')valid=typeof data.trimmed==='boolean';
 else if(type==='error')valid=typeof data.code==='string'&&typeof data.message==='string'&&(data.retry_after_ms===null||count(data.retry_after_ms));
 else if(type==='agent_phase')valid=phases.includes(String(data.phase));
 else if(['tool_proposed','approval_required','question_required','tool_started','tool_result'].includes(type))valid=validStep(data);
 if(!valid)throw new Error('Invalid Agent event');
 return {type,data} as unknown as AgentStreamEvent;
}
/** This contract never accepts tool events on the ordinary conversation parser. */
export function consumeAgentStream(response:Response,onEvent:(event:AgentStreamEvent)=>void):Promise<void> {
 return consumeAiFrames(response,normalize,onEvent,{maxFrameBytes:512*1024});
}
