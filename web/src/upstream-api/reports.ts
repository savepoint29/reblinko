import { nativeClient } from './client';
/** Native raw font bytes are requested only when a stored local face is selected. */
export async function loadNativeFontData(name: string): Promise<{ name: string; fileData: string }> {
  const blob = await nativeClient().getFontData({ name });
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let binary = '';
  for (let start = 0; start < bytes.length; start += 8192) {
    binary += String.fromCharCode(...bytes.subarray(start, start + 8192));
  }
  return { name, fileData: btoa(binary) };
}

export async function loadDailyNoteCount() {
  return nativeClient().analyticsDaily();
}
export async function loadMonthlyStats(input: { month: string }) {
  const stats = await nativeClient().analyticsMonthly(input);
  return {
    noteCount: stats.note_count,
    totalWords: stats.total_words,
    maxDailyWords: stats.max_daily_words,
    activeDays: stats.active_days,
    tagStats: stats.tag_stats.map(tag => ({ tagName: tag.tag_name, count: tag.count })),
  };
}
export async function listNativeFonts(input: { category?: string } = {}) {
  return (await nativeClient().fontsList(input)).map(font => ({
    id: font.id, name: font.name, displayName: font.display_name, url: font.url,
    isLocal: font.is_local, isSystem: font.is_system, weights: font.weights,
    category: font.category, sortOrder: font.sort_order,
    createdAt: new Date(font.created_at_millis), updatedAt: new Date(font.updated_at_millis),
  }));
}
export type UpstreamMonthlyStats = Awaited<ReturnType<typeof loadMonthlyStats>>;
export type UpstreamFont = Awaited<ReturnType<typeof listNativeFonts>>[number];
/** Stored unsupported entries remain visible with an explicit reason. */
export function fontUnavailableReason(font: Pick<UpstreamFont, 'name' | 'isSystem' | 'isLocal' | 'url'>): string | undefined {
  if (!font.name || font.name.length > 255 || /[\x00-\x1f\x7f'"\\<>{};]/.test(font.name)) return '字体名称不受支持';
  if (font.isSystem || font.isLocal) return undefined;
  if (!font.url) return '没有可加载的字体资源';
  try {
    const url = new URL(font.url, window.location.origin);
    if (url.origin !== window.location.origin || !url.pathname.startsWith('/fonts/')) return '远程字体暂未开放';
  } catch { return '字体资源地址无效'; }
  return undefined;
}
