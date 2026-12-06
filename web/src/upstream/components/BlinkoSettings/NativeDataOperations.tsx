import { createContext, useContext, useEffect, useRef, useState } from 'react';
import { Button, Card, CardBody } from '@heroui/react';
import { useTranslation } from 'react-i18next';
import type { OperationResponse } from '../../../generated';
import { nativeClient } from '../../../upstream-api/client';
import { downloadDataOperation } from '../../../upstream-api/dataOperations';
import { CollapsibleCard } from '../Common/CollapsibleCard';
import { Item } from './Item';
import { ImportSetting } from './ImportSetting';
import { ExportSetting } from './ExportSetting';

interface OperationsContext {
  busy: boolean; maintenance: boolean;
  submit: (action: () => Promise<OperationResponse | void>) => Promise<boolean>;
}
const Context = createContext<OperationsContext | null>(null);
export function useNativeDataOperations() {
  const context = useContext(Context);
  if (!context) throw new Error('Data operation settings require NativeDataOperations');
  return context;
}
export function NativeDataOperations({ superadmin }: { superadmin: boolean }) {
  const { t } = useTranslation();
  const [operations, setOperations] = useState<OperationResponse[]>([]);
  const [maintenance, setMaintenance] = useState(false);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [actionError, setActionError] = useState('');
  const [statusError, setStatusError] = useState('');
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      try {
        const [rows,status] = await Promise.all([nativeClient().listOperations(controller.signal),nativeClient().getMaintenance(controller.signal)]);
        if (!controller.signal.aborted) { setOperations(rows.operations); setMaintenance(status.active); setStatusError(''); }
      } catch (error) { if (!controller.signal.aborted) setStatusError(error instanceof Error ? error.message : 'Could not load data operation status'); }
      finally { if (!controller.signal.aborted) { setLoading(false); timer = setTimeout(poll, 2000); } }
    }
    void poll();
    return () => { mounted.current = false; controller.abort(); clearTimeout(timer); };
  }, []);
  async function submit(action: () => Promise<OperationResponse | void>) {
    setBusy(true); setActionError('');
    try {
      const operation = await action();
      if (operation && mounted.current) setOperations(rows => [operation, ...rows.filter(row => row.id !== operation.id)]);
      return true;
    } catch (error) { if (mounted.current) setActionError(error instanceof Error ? error.message : 'Data operation failed'); return false; }
    finally { if (mounted.current) setBusy(false); }
  }
  return <Context.Provider value={{busy: busy || loading || !!statusError, maintenance, submit}}>
    <div className="space-y-4" aria-label="Data operations">
      {loading && <div role="status">{t('loading')}</div>}
      {(actionError || statusError) && <div role="alert" className="text-danger whitespace-pre-wrap">{actionError || statusError}</div>}
      {maintenance && <div role="status" className="text-warning">备份维护中，写入和附件变更任务暂时暂停。</div>}
      <ImportSetting />
      <ExportSetting />
      {superadmin && <CollapsibleCard icon="tabler:database-export" title={t('backup', 'Backup')}>
        <Item leftContent={<div className="space-y-2"><div>完整实例备份</div><p className="text-desc text-xs">包含数据库、附件及私密凭据，归档未加密。请安全保管。</p></div>} rightContent={<Button color="primary" isDisabled={busy || maintenance || loading || !!statusError} onPress={() => {
          if (window.confirm('暂停写入和附件变更任务，创建完整实例备份？')) void submit(() => nativeClient().createBackup());
        }}>{t('backup', 'Backup')}</Button>} />
        <p className="text-sm text-default-500">恢复仅支持离线的新空实例：停止目标服务器，准备未迁移的空数据库和空附件目录，使用匹配版本的 blinko-native restore /backup/instance.zip。恢复成功后再启动目标实例。源与目标 PostgreSQL 主版本须一致；不支持在线覆盖恢复。</p>
      </CollapsibleCard>}
      <CollapsibleCard icon="tabler:progress-check" title="数据操作状态">
        <div className="space-y-3">
          {!loading && !statusError && !operations.length && <p className="text-default-400">暂无数据操作</p>}
          {operations.map(operation => <Card key={operation.id} className="bg-default-50" data-testid={`operation-${operation.id}`}><CardBody className="gap-2">
            <div className="flex flex-wrap justify-between gap-2"><strong>{operation.kind}</strong><span role="status">{operation.state} ({operation.processed}/{operation.total})</span></div>
            {operation.kind === 'import.notes' && operation.artifact && <p className="text-sm" data-testid="import-result">新建 {String(operation.artifact.new_count ?? 0)} / 重复 {String(operation.artifact.duplicate_count ?? 0)} / 冲突 {String(operation.artifact.conflict_count ?? 0)}</p>}
            {operation.error_code && <p role="alert" className="text-danger">{operation.error_code === 'unsupported_html_resources' ? 'ZIP 不支持 HTML 资源属性，请改用 Markdown 链接或图片。' : operation.error_code}</p>}
            <div className="flex justify-end gap-2">
              {operation.state === 'succeeded' && operation.artifact && (['backup.create','export.notes'].includes(operation.kind) || (operation.kind === 'import.notes' && typeof operation.artifact.name === 'string')) && <Button size="sm" variant="flat" isDisabled={busy} onPress={() => { void submit(() => downloadDataOperation(operation)); }}>{operation.kind === 'import.notes' ? '下载报告' : t('download')}</Button>}
              {['pending','running'].includes(operation.state) && operation.kind !== 'backup.create' && <Button size="sm" variant="flat" isDisabled={busy || maintenance} onPress={() => { void submit(() => nativeClient().cancelOperation(operation.id)); }}>{t('cancel')}</Button>}
            </div>
            {operation.kind === 'import.notes' && operation.state === 'cancelled' && <p className="text-sm text-default-500">已导入的笔记将保留。</p>}
          </CardBody></Card>)}
        </div>
      </CollapsibleCard>
    </div>
  </Context.Provider>;
}
