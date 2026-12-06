// Run after tsc emits both web entrypoints into the supplied temporary root.
const assert=require('node:assert/strict');const path=require('node:path');
const {consumeAiStream}=require(path.resolve(process.argv[2],'web/src/ai-stream.js'));
const {consumeConversationStream}=require(path.resolve(process.argv[2],'web/src/conversation-stream.js'));
const selection={provider_id:'11111111-1111-4111-8111-111111111111',model_id:'22222222-2222-4222-8222-222222222222',provider_name:'Provider',model_label:'Writer',model:'writer-model',protocol:'openai-compatible',configuration_revision:2,budget:{context_window:16000,default_output_tokens:2048,max_output_tokens:2048}};
function response(text){return new Response(new ReadableStream({start(c){c.enqueue(new TextEncoder().encode(text));c.close();}}),{headers:{'content-type':'text/event-stream'}});}
(async()=>{for(const [consume,ids,done] of [[consumeAiStream,{request_id:'r'},{finish_reason:'stop'}],[consumeConversationStream,{request_id:'r',run_id:'r',conversation_id:'c',message_id:'m'},{status:'completed',finish_reason:'stop'}]]){
 const stream=s=>'event: start\ndata: '+JSON.stringify({...ids,selection:s})+'\n\nevent: done\ndata: '+JSON.stringify(done)+'\n\n';
 const events=[];await consume(response(stream(selection)),e=>events.push(e));assert.deepEqual(events[0].data.selection,selection);
 for(const s of [{...selection,configuration_revision:-1},{...selection,model:42},{...selection,provider_id:{}},{...selection,budget:{...selection.budget,context_window:3}},{...selection,budget:{...selection.budget,max_output_tokens:16000}},{...selection,model:'m'.repeat(513)}]) await assert.rejects(()=>consume(response(stream(s)),()=>{}));
 await consume(response(stream(null)),()=>{});
}console.log('AI model metadata: both SSE consumers validate safe snapshot and budget bounds; legacy/null starts accepted');})().catch(e=>{console.error(e);process.exitCode=1});
