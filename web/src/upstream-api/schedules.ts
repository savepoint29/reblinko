import { nativeClient } from './client';
export const listSchedules = () => nativeClient().listSchedules();
export const saveArchiveSchedule = (enabled:boolean, archive_days:number, interval_seconds=86400) => nativeClient().upsertSchedule({task:'archiveBlinko',enabled,archive_days,interval_seconds});
