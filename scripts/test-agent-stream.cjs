const assert=require('node:assert/strict');
const path=require('node:path');
const {consumeAgentStream}=require(path.resolve(process.argv[2],'web/src/agent-stream.js'));
const {consumeConversationStream}=require(path.resolve(process.argv[2],'web/src/conversation-stream.js'));
const id='00000000-0000-4000-8000-000000000001';
const frame=(type,data)=>`event: ${type}\ndata: ${JSON.stringify(data)}\n\n`;
const start=frame('start',{request_id:id,run_id:id,conversation_id:id,message_id:id,selection:null});
const done=frame('done',{status:'completed',finish_reason:'stop'});
const step={id,run_id:id,sequence:1,round:1,call_id:'c1',alias:'notes_search',name:'notes.search',source:{kind:'builtin'},effect:'read',arguments:{query:'hello'},target_snapshot:null,version:0,state:'proposed',result:null,error:null,approval_expires_at:'2026-10-22T12:00:00Z'};
function response(s){let at=0;const bytes=new TextEncoder().encode(s);return new Response(new ReadableStream({pull(c){if(at===bytes.length)c.close();else{const next=Math.min(at+7,bytes.length);c.enqueue(bytes.slice(at,next));at=next;}}}),{headers:{'content-type':'text/event-stream'}});}
(async()=>{
 const events=[];await consumeAgentStream(response(start+frame('agent_phase',{phase:'model'})+frame('tool_proposed',step)+frame('delta',{text:'你好'})+done),e=>events.push(e));assert.deepEqual(events.map(e=>e.type),['start','agent_phase','tool_proposed','delta','done']);
 for(const bad of [{...step,version:-1},{...step,state:'invented'},{...step,arguments:{query:'x'.repeat(16385)}},{...step,state:'succeeded',result:{content:'x'.repeat(65537),is_error:false,certainty:'known',source_note_ids:[]}}])await assert.rejects(()=>consumeAgentStream(response(start+frame('tool_result',bad)+done),()=>{}));
 await assert.rejects(()=>consumeAgentStream(response(start+frame('delta',{text:'x'.repeat(524289)})+done),()=>{}));
 await assert.rejects(()=>consumeAgentStream(response(start+frame('untrusted_tool',step)+done),()=>{}));
 await assert.rejects(()=>consumeAgentStream(response(start),()=>{}));
 await assert.rejects(()=>consumeConversationStream(response(start+frame('tool_proposed',step)+done),()=>{}));
 const question={...step,alias:'interaction_ask_user',name:'interaction.ask_user',effect:'ask_user',state:'awaiting_answer',arguments:{question:'哪年？',options:['2024','2025']}};
 const interaction=[];await consumeAgentStream(response(start+frame('agent_phase',{phase:'awaiting_answer'})+frame('question_required',question)+frame('tool_result',{...question,state:'answered',version:1,result:{content:JSON.stringify({answer:'2024'}),is_error:false,certainty:'known',source_note_ids:[]}})+done),e=>interaction.push(e));assert(interaction.some(e=>e.type==='question_required'));
 await assert.rejects(()=>consumeConversationStream(response(start+frame('question_required',question)+done),()=>{}));
 const material={...step,alias:'notes_summarize_range',name:'notes.summarize_range',state:'succeeded',result:{content:'{}',is_error:false,certainty:'known',source_note_ids:Array.from({length:12},(_,i)=>i+1)}};
 await consumeAgentStream(response(start+frame('tool_result',material)+done),()=>{});
 await assert.rejects(()=>consumeAgentStream(response(start+frame('tool_result',{...material,name:'notes.search',alias:'notes_search'})+done),()=>{}));
 console.log('Agent SSE bounds/types/order, UTF-8 and old-parser isolation: passed');
})().catch(e=>{console.error(e);process.exitCode=1});
