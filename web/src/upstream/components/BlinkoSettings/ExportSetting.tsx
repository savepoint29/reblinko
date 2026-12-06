import { observer } from 'mobx-react-lite';
import { Button, Card, Select, SelectItem } from '@heroui/react';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Item } from './Item';
import { Icon } from '../Common/Iconify/icons';
import { CollapsibleCard } from '../Common/CollapsibleCard';
import { useNativeDataOperations } from './NativeDataOperations';
import { nativeClient } from '../../../upstream-api/client';
import type { NoteResponse } from '../../../generated';
export const ExportSetting = observer(() => {
  const { t } = useTranslation();
  const {busy,maintenance,submit} = useNativeDataOperations();
  const [format,setFormat]=useState<'json'|'markdown'|'zip'>('json');
  const [notes,setNotes]=useState<NoteResponse[]>([]);
  const [page,setPage]=useState(1);
  const [selected,setSelected]=useState<number|null>(null);
  const [loading,setLoading]=useState(false);
  const [error,setError]=useState('');
  useEffect(()=>{
    if(format!=='markdown') return;
    let active=true;setLoading(true);setError('');
    nativeClient().listNotes({page,size:20}).then(result=>{if(active)setNotes(result.items);}).catch(error=>{if(active)setError(error instanceof Error?error.message:'无法加载笔记');}).finally(()=>{if(active)setLoading(false);});
    return ()=>{active=false;};
  },[format,page]);
  return <CollapsibleCard icon="tabler:file-export" title={t('export')}>
    <Card shadow="none" className="flex flex-col p-4 bg-background">
      <Item leftContent={t('export-format')} rightContent={<Select aria-label={t('export-format')} selectedKeys={[format]} onSelectionChange={keys=>{const key=Array.from(keys)[0];if(key==='json'||key==='markdown'||key==='zip'){setFormat(key);setSelected(null);setPage(1);}}} className="w-[200px]"><SelectItem key="json">JSON v2</SelectItem><SelectItem key="markdown">Markdown (.md)</SelectItem><SelectItem key="zip">Markdown + 附件 ZIP</SelectItem></Select>} />
      {format==='markdown' ? <div className="flex flex-col gap-2" data-testid="markdown-note-picker">
        <p>选择一条笔记导出 Markdown</p>
        {loading?<p role="status">加载笔记…</p>:<div role="radiogroup" aria-label="选择导出笔记">{notes.map(note=><label key={note.id} className="flex gap-2 p-2"><input type="radio" name="markdown-note" value={note.id} checked={selected===note.id} onChange={()=>setSelected(note.id)} /><span className="truncate">{note.content.trim().slice(0,100)||'空白笔记'}</span></label>)}</div>}
        {error&&<p role="alert">{error}</p>}
        {!loading&&!notes.length&&!error&&<p>此页没有笔记。</p>}
        <div className="flex gap-2"><Button size="sm" isDisabled={loading||page<=1} onPress={()=>{setPage(page-1);setSelected(null);}}>上一页</Button><span>第 {page} 页</span><Button size="sm" isDisabled={loading||notes.length<20} onPress={()=>{setPage(page+1);setSelected(null);}}>下一页</Button></div>
      </div>:<Item leftContent={t('time-range')} rightContent={<Button variant="flat" isDisabled>{t('all')}</Button>} />}
      <p className="text-desc text-xs">保留原始 UTC 时间、来源身份、内容、类型、状态和 metadata。ZIP 包含本人笔记引用的可读取附件字节。JSON / 单条 Markdown 保留附件链接但不包含字节，请选择 ZIP 携带附件。最多 1,000 条笔记，正文各限 1 MiB；JSON / Markdown 各限 8 MiB；ZIP 压缩 128 MiB、展开 256 MiB、5,000 条目，附件遵循服务器上传限额。外部 URL 不抓取；评论、历史及分享授权不包含。完成后在数据操作状态中下载。</p>
      <div className="flex justify-end"><Button className="mt-4" color="primary" isLoading={busy} isDisabled={busy||maintenance||(format==='markdown'&&selected===null)} onPress={()=>{void submit(()=>nativeClient().exportTransfer({format,...(format==='markdown'?{note_ids:[selected!]}:{})}));}} startContent={<Icon icon="system-uicons:arrow-top-right" width="24" height="24" />}>{t('export')}</Button></div>
    </Card>
  </CollapsibleCard>;
});
