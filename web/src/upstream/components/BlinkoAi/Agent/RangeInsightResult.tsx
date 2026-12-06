import { useState } from 'react';
import type { AgentStep } from '../../../../generated';
type Data = Record<string, any>;
export function insightData(step: AgentStep): Data | null {
    if (!['notes.summarize_range', 'notes.stats'].includes(step.name) || !step.result) return null;
    try { const data=JSON.parse(step.result.content); return data && typeof data==='object' && !Array.isArray(data) ? data : null; } catch { return null; }
}
export function RangeInsightResult({step}:{step:AgentStep}) {
    const [page,setPage]=useState(0), data=insightData(step);
    if (!data) return null;
    if (data.source_unavailable) return <p>Summary source unavailable.</p>;
    const filter=data.filter ?? {}, notes=Array.isArray(data.notes) ? data.notes : [], months=Array.isArray(data.months) ? data.months : [], tags=Array.isArray(data.top_tags) ? data.top_tags : [];
    return <section data-testid="range-insight-result" className="space-y-2 text-sm">
        <p>{String(filter.date_from ?? '')} – {String(filter.date_to ?? '')} · {String(filter.timezone ?? '')}</p>
        <p>Archived: {filter.include_archived ? 'included' : 'excluded'} · Recycle bin excluded · Your notes only</p>
        <p>Types: {Array.isArray(filter.types) && filter.types.length ? filter.types.join(', ') : 'all'} · Tags: {Array.isArray(filter.tag_ids) && filter.tag_ids.length ? filter.tag_ids.join(', ') : 'all'}</p>
        {data.as_of && <p>Snapshot: {String(data.as_of)} · historical values</p>}
        {data.code==='range_too_large' ? <p>{String(data.suggestion)} ({String(data.reason)}) · {String(data.included_count)} / {String(data.matched_count)}</p> : data.kind==='range_summary_material' ? <>
            <p>Complete material: {String(data.included_count)} / {String(data.matched_count)} notes.</p>
            {!notes.length && <p>No notes in this range.</p>}
            <ul>{notes.slice(page*20,page*20+20).map((note:Data) => <li key={note.note_id}><a className="text-primary" href={`/detail?id=${Number(note.note_id)}`} target="_blank" rel="noopener noreferrer">Note {Number(note.note_id)}</a> · {String(note.created_at)} · revision {String(note.revision)}</li>)}</ul>
            {notes.length>20 && <div className="flex gap-2"><button type="button" disabled={page===0} onClick={()=>setPage(p=>p-1)}>Previous sources</button><span>{page+1} / {Math.ceil(notes.length/20)}</span><button type="button" disabled={(page+1)*20>=notes.length} onClick={()=>setPage(p=>p+1)}>Next sources</button></div>}
        </> : data.kind==='range_statistics' ? <>
            <p>Notes: {String(data.total_notes)} · Active days: {String(data.active_days)}</p>
            <p>Attachment references: {String(data.attachment_references)} · Image references: {String(data.image_references)} (references, not unique files)</p>
            <p>Peak months: {Array.isArray(data.peak_months) && data.peak_months.length ? data.peak_months.join(', ') : 'none'}</p>
            <table className="text-left"><caption>Notes by month</caption><thead><tr><th>Month</th><th>Count</th></tr></thead><tbody>{months.map((m:Data)=><tr key={m.month}><td className="pr-4">{String(m.month)}</td><td>{String(m.count)}</td></tr>)}</tbody></table>
            {tags.length>0 && <ul aria-label="Top tags">{tags.map((tag:Data)=><li key={tag.id}>{String(tag.name)}: {String(tag.count)}</li>)}</ul>}
        </> : <p>Range result unavailable.</p>}
    </section>;
}
