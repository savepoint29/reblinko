import { observer } from 'mobx-react-lite';
import { Button, Input, Switch } from '@heroui/react';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Icon } from '@/components/Common/Iconify/icons';
import { PromiseCall } from '@/store/standard/PromiseState';
import { Item } from './Item';
import { CollapsibleCard } from '../Common/CollapsibleCard';
import { listSchedules, saveArchiveSchedule } from '../../../upstream-api/schedules';

export const TaskSetting = observer(() => {
  const { t } = useTranslation();
  const [days, setDays] = useState('90');
  const [enabled, setEnabled] = useState(false);
  const [interval, setIntervalSeconds] = useState(86400);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [ready,setReady]=useState(false);
  const [retry,setRetry]=useState(0);
  useEffect(() => {
    let alive = true;setLoading(true);setError('');setReady(false);
    listSchedules().then(rows => {
      if (!alive) return;
      setReady(true);
      const archive = rows.find(row => row.task === 'archiveBlinko');
      if (archive) { setDays(String(archive.archive_days)); setEnabled(archive.enabled); setIntervalSeconds(archive.interval_seconds); }
    }).catch(e => { if (alive) setError(String(e)); }).finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [retry]);
  const save = async (nextEnabled:boolean) => {
    const count = Number(days);
    if (!Number.isInteger(count) || count < 1 || count > 36500) { setError('请输入 1–36500 天'); return; }
    setLoading(true); setError('');
    try { const row = await saveArchiveSchedule(nextEnabled, count, interval); setEnabled(row.enabled); }
    catch (e) { setError(String(e)); throw e; }
    finally { setLoading(false); }
  };
  return <CollapsibleCard icon="tabler:clock" title={t('schedule-task')}>
    <Item leftContent={<>{t('schedule-archive-blinko')}</>} rightContent={<div className="flex gap-4">
      <Input value={days} onChange={e => setDays(e.target.value)} onBlur={() => { if (!loading && ready) void PromiseCall(save(enabled)).catch(()=>{}); }} className="w-[120px]" labelPlacement="outside" endContent={t('days')} type="number" min={1} max={36500} isDisabled={loading || !ready} />
      <Switch thumbIcon={loading ? <Icon icon="eos-icons:three-dots-loading" width="24" height="24" /> : null} isDisabled={loading || !ready} isSelected={enabled} onChange={e => { void PromiseCall(save(e.target.checked)).catch(()=>{}); }} />
    </div>} />
    <p className="text-desc text-xs">按固定间隔运行（默认每 24 小时），从启用时间开始计时。</p>
    {error && <div role="alert" className="text-danger text-sm">{error}{!ready && <Button onPress={()=>setRetry(v=>v+1)}>重试</Button>}</div>}
  </CollapsibleCard>;
});
