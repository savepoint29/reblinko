import { useEffect, useState } from 'react';
import type { AgentStep } from '../../../../generated';
export function AgentQuestionCard({step,active,pending,onAnswer}:{step:AgentStep;active:boolean;pending:boolean;onAnswer:(answer:string)=>Promise<void>}) {
    const [answer,setAnswer]=useState(''),[now,setNow]=useState(Date.now());
    useEffect(()=>{const timer=setInterval(()=>setNow(Date.now()),1000);return()=>clearInterval(timer);},[]);
    const question=typeof step.arguments.question==='string' ? step.arguments.question : '';
    const options=Array.isArray(step.arguments.options) ? step.arguments.options.filter((s):s is string=>typeof s==='string') : [];
    const waiting=step.state==='awaiting_answer',expired=now>=Date.parse(step.approval_expires_at),canAnswer=waiting && active && !expired;
    let accepted='';try {accepted=JSON.parse(step.result?.content ?? '{}').answer ?? '';} catch {}
    return <section data-testid="agent-question" className="space-y-2 border rounded p-3">
        <strong>Additional information needed</strong><p>{question}</p><p className="text-xs">Answering continues this task. It does not approve any write.</p>
        {canAnswer ? <form onSubmit={e=>{e.preventDefault();if(answer.trim() && [...answer].length<=2000)void onAnswer(answer);}}>
            <div className="flex flex-wrap gap-2">{options.map(option=><button key={option} type="button" disabled={pending} className="border rounded px-2 py-1" onClick={()=>setAnswer(option)}>{option}</button>)}</div>
            <label className="block">Answer Agent question<textarea aria-label="Answer Agent question" className="block w-full border rounded bg-background p-2" value={answer} disabled={pending} onChange={e=>setAnswer(e.target.value)}/></label>
            <p className="text-xs">{[...answer].length} / 2000 characters · Expires {new Date(step.approval_expires_at).toLocaleTimeString()}</p>
            <button type="submit" className="border rounded px-3 py-1" disabled={pending || !answer.trim() || [...answer].length>2000}>Submit answer</button>
        </form> : <p>{step.state==='answered' ? `Answered: ${accepted}` : expired ? 'Question expired. Send a new message to continue.' : 'This question is no longer active.'}</p>}
    </section>;
}
