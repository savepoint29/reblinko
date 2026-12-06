import { observer } from 'mobx-react-lite';
import { Button } from '@heroui/react';
import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useMediaQuery } from 'usehooks-ts';
import { Item, ItemWithTooltip } from './Item';
import { CollapsibleCard } from '../Common/CollapsibleCard';
import { useNativeDataOperations } from './NativeDataOperations';
import { nativeClient } from '../../../upstream-api/client';
import { preflightNotesFile } from '../../../upstream-api/dataOperations';
import type { ImportPreviewResponse } from '../../../generated';
export const ImportSetting = observer(() => {
  const { t } = useTranslation();
  const isPc = useMediaQuery('(min-width: 768px)');
  const {busy,maintenance,submit} = useNativeDataOperations();
  const input = useRef<HTMLInputElement>(null);
  const [file,setFile] = useState<File | null>(null);
  const [preview,setPreview] = useState<ImportPreviewResponse | null>(null);
  return <CollapsibleCard icon="tabler:file-import" title={t('import')}>
    <Item type={isPc ? 'row' : 'col'} leftContent={<ItemWithTooltip content="导入笔记 JSON / Markdown / ZIP" toolTipContent={<div>支持 JSON v1/v2、UTF-8 Markdown（各 8 MiB）和含附件 ZIP（压缩 128 MiB / 展开 256 MiB，最多 1,000 条笔记、5,000 条目）。笔记正文限 1 MiB，附件遵循服务器上传限额。v2 保留原始时间和来源身份；重复跳过，来源变化报告冲突，不覆盖现有笔记。v1 没有原始时间。ZIP 导入包内附件字节；外部 URL 不抓取。评论、历史及分享授权不导入。</div>} />} rightContent={<div className="flex flex-col gap-2 items-end">
      <input ref={input} type="file" accept="application/json,text/markdown,application/zip,.json,.md,.markdown,.zip" aria-label="Import notes file" disabled={busy || maintenance} onChange={event => {setFile(event.target.files?.[0] || null);setPreview(null);}} />
      <Button color="primary" isLoading={busy} isDisabled={!file || busy || maintenance} onPress={() => { void submit(async () => {
        if (!file) throw new Error('请选择笔记文件');
        if (!preview) { const result = await preflightNotesFile(file); setPreview(result); return; }
        let operation;
        try { operation = await nativeClient().submitTransferImport(preview.preview_id); }
        catch (error) { setPreview(null); throw error; }
        setPreview(null); setFile(null); if (input.current) input.current.value = '';
        return operation;
      }); }}>{preview ? '确认导入' : '预检文件'}</Button>
      {preview && <div role="status" className="text-sm max-w-md whitespace-pre-wrap" data-testid="import-preview">
        <p>新建 {preview.new_count} / 重复 {preview.duplicate_count} / 冲突 {preview.conflict_count}</p>
        <p>预检 30 分钟内有效；最终计数以任务结果为准。冲突和重复项不会覆盖现有笔记。</p>
        {preview.warnings.map((warning,index) => <p key={index}>{warning}</p>)}
      </div>}
    </div>} />
  </CollapsibleCard>;
});
