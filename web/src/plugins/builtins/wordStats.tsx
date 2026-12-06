import { useEffect, useState } from 'react';
import { Input, Switch } from '@heroui/react';
import type { BlinkoPluginContext, BlinkoPluginDefinition } from '../types';

export interface WordStatsSettings {
  wpm: number;
  showReadingTime: boolean;
  showOnCards: boolean;
  showInEditor: boolean;
}

const DEFAULT_SETTINGS: WordStatsSettings = {
  wpm: 220,
  showReadingTime: true,
  showOnCards: true,
  showInEditor: true,
};

const SETTINGS_KEY = 'settings';

/**
 * Counts CJK characters plus Unicode letter/number words for mixed-language notes.
 */
export function countWordsAndChars(markdown: string): { words: number; chars: number } {
  const trimmed = markdown.trim();
  if (!trimmed) return { words: 0, chars: 0 };
  const cjkMatches = trimmed.match(/[\u3400-\u9fff\uf900-\ufaff\u3040-\u30ff\uac00-\ud7af]/g);
  const cjkCount = cjkMatches ? cjkMatches.length : 0;
  const withoutCjk = trimmed.replace(
    /[\u3400-\u9fff\uf900-\ufaff\u3040-\u30ff\uac00-\ud7af]/g,
    ' ',
  );
  const wordMatches = withoutCjk.match(
    /[\p{L}\p{N}][\p{L}\p{N}\p{M}]*(?:['’-][\p{L}\p{N}][\p{L}\p{N}\p{M}]*)*/gu,
  );
  const nonCjkCount = wordMatches ? wordMatches.length : 0;
  const chars = trimmed.replace(/\s+/g, '').length;
  return { words: cjkCount + nonCjkCount, chars };
}

function formatStatsBadge(text: string, settings: WordStatsSettings): string {
  const { words, chars } = countWordsAndChars(text);
  if (words === 0 && chars === 0) return '0 words';
  const parts = [`${words} words`];
  if (settings.showReadingTime) {
    const minutes = Math.max(1, Math.ceil(words / Math.max(50, settings.wpm)));
    parts.push(`${minutes} min read`);
  }
  return parts.join(' · ');
}

function parseSettings(raw: unknown): WordStatsSettings {
  if (!raw || typeof raw !== 'object') return { ...DEFAULT_SETTINGS };
  const obj = raw as Partial<WordStatsSettings>;
  const wpm = typeof obj.wpm === 'number' && Number.isFinite(obj.wpm)
    ? Math.min(1000, Math.max(50, Math.round(obj.wpm)))
    : DEFAULT_SETTINGS.wpm;
  return {
    wpm,
    showReadingTime: typeof obj.showReadingTime === 'boolean' ? obj.showReadingTime : DEFAULT_SETTINGS.showReadingTime,
    showOnCards: typeof obj.showOnCards === 'boolean' ? obj.showOnCards : DEFAULT_SETTINGS.showOnCards,
    showInEditor: typeof obj.showInEditor === 'boolean' ? obj.showInEditor : DEFAULT_SETTINGS.showInEditor,
  };
}

interface WordStatsState {
  settings: WordStatsSettings;
  listeners: Set<() => void>;
}

const settingsByContext = new WeakMap<BlinkoPluginContext, WordStatsState>();

function getSettingsState(ctx: BlinkoPluginContext): WordStatsState {
  let state = settingsByContext.get(ctx);
  if (!state) {
    state = { settings: { ...DEFAULT_SETTINGS }, listeners: new Set() };
    settingsByContext.set(ctx, state);
  }
  return state;
}

function notifySettingsChanged(state: WordStatsState): void {
  for (const listener of Array.from(state.listeners)) {
    try {
      listener();
    } catch {
      // Isolate listener errors.
    }
  }
}

function WordStatsSettingsPanel({ ctx }: { ctx: BlinkoPluginContext }) {
  const [settings, setSettings] = useState<WordStatsSettings>(
    () => ({ ...getSettingsState(ctx).settings }),
  );
  const [wpmText, setWpmText] = useState<string>(
    () => String(getSettingsState(ctx).settings.wpm),
  );
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let active = true;
    const state = getSettingsState(ctx);
    setSettings({ ...state.settings });
    setWpmText(String(state.settings.wpm));
    void ctx.storage.get(SETTINGS_KEY).then((loaded) => {
      if (!active) return;
      const parsed = parseSettings(loaded);
      state.settings = parsed;
      notifySettingsChanged(state);
      setSettings(parsed);
      setWpmText(String(parsed.wpm));
    });
    return () => {
      active = false;
    };
  }, [ctx]);

  const persist = async (next: WordStatsSettings): Promise<boolean> => {
    setSaving(true);
    try {
      await ctx.storage.set(SETTINGS_KEY, next);
      const state = getSettingsState(ctx);
      state.settings = next;
      notifySettingsChanged(state);
      setSettings(next);
      setWpmText(String(next.wpm));
      ctx.ui.toastSuccess('Word Stats settings saved');
      return true;
    } catch (error) {
      ctx.ui.toastError(error instanceof Error ? error.message : 'Failed to save settings');
      return false;
    } finally {
      setSaving(false);
    }
  };

  const commitWpm = async () => {
    const trimmed = wpmText.trim();
    const parsed = Number(trimmed);
    if (!trimmed || !Number.isFinite(parsed) || parsed < 50 || parsed > 1000) {
      ctx.ui.toastError('Reading speed must be between 50 and 1000 WPM');
      setWpmText(String(settings.wpm));
      return;
    }
    const rounded = Math.round(parsed);
    if (rounded === settings.wpm) {
      setWpmText(String(rounded));
      return;
    }
    const ok = await persist({ ...settings, wpm: rounded });
    if (!ok) {
      setWpmText(String(settings.wpm));
    }
  };

  return (
    <div className="flex flex-col gap-4 py-2">
      <div className="flex items-center justify-between gap-4">
        <div>
          <div className="text-sm font-medium">Show on Note Cards</div>
          <div className="text-xs text-desc">Display word count badge in each note card footer.</div>
        </div>
        <Switch
          size="sm"
          isDisabled={saving}
          isSelected={settings.showOnCards}
          onValueChange={(v) => void persist({ ...settings, showOnCards: v })}
        />
      </div>
      <div className="flex items-center justify-between gap-4">
        <div>
          <div className="text-sm font-medium">Show in Editor Footer</div>
          <div className="text-xs text-desc">Display live stats below the Markdown editor.</div>
        </div>
        <Switch
          size="sm"
          isDisabled={saving}
          isSelected={settings.showInEditor}
          onValueChange={(v) => void persist({ ...settings, showInEditor: v })}
        />
      </div>
      <div className="flex items-center justify-between gap-4">
        <div>
          <div className="text-sm font-medium">Include Reading Time</div>
          <div className="text-xs text-desc">Estimate reading minutes based on words per minute.</div>
        </div>
        <Switch
          size="sm"
          isDisabled={saving}
          isSelected={settings.showReadingTime}
          onValueChange={(v) => void persist({ ...settings, showReadingTime: v })}
        />
      </div>
      <Input
        type="number"
        size="sm"
        variant="bordered"
        label="Reading Speed (WPM)"
        description="50–1000 WPM (saved on blur or Enter)"
        min={50}
        max={1000}
        isDisabled={saving}
        value={wpmText}
        onValueChange={setWpmText}
        onBlur={() => void commitWpm()}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            void commitWpm();
          }
        }}
      />
    </div>
  );
}

export const wordStatsPlugin: BlinkoPluginDefinition = {
  manifest: {
    id: 'blinko.word-stats',
    name: 'Word Count & Reading Time',
    version: '1.0.0',
    description: 'Shows CJK/Unicode word count and estimated reading time on note cards and in the editor footer.',
    author: 'Blinko',
    icon: 'tabler:file-analytics',
    permissions: ['ui:card-footer', 'ui:editor-footer', 'storage:plugin'],
    defaultEnabled: true,
    hasSettings: true,
  },

  async activate(ctx) {
    const state = getSettingsState(ctx);
    const activeCleanups = new Set<() => void>();
    ctx.onDispose(() => {
      for (const cleanup of Array.from(activeCleanups)) {
        cleanup();
      }
      activeCleanups.clear();
      state.listeners.clear();
      settingsByContext.delete(ctx);
    });

    try {
      const saved = await ctx.storage.get(SETTINGS_KEY);
      state.settings = parseSettings(saved);
    } catch {
      state.settings = { ...DEFAULT_SETTINGS };
    }

    ctx.ui.addCardFooterSlot({
      name: 'blinko.word-stats:card',
      order: 10,
      content: (note) => {
        const badge = document.createElement('span');
        badge.className = 'text-[11px] text-desc select-none px-1';
        if (!state.settings.showOnCards) {
          badge.style.display = 'none';
          return badge;
        }
        badge.textContent = formatStatsBadge(note?.content ?? '', state.settings);
        return badge;
      },
    });

    ctx.ui.addEditorFooterSlot({
      name: 'blinko.word-stats:editor',
      order: 10,
      content: () => {
        const badge = document.createElement('span');
        badge.className = 'text-xs text-desc select-none px-2';

        const update = () => {
          badge.textContent = formatStatsBadge(ctx.editor.getText(), state.settings);
        };

        let timer: number | null = null;
        let stopped = false;

        const stopTimer = () => {
          if (timer !== null) {
            window.clearInterval(timer);
            timer = null;
          }
        };

        const stop = () => {
          if (stopped) return;
          stopped = true;
          stopTimer();
          badge.removeEventListener('blinko:unmount', stop);
          state.listeners.delete(syncVisibility);
          activeCleanups.delete(stop);
        };

        const syncVisibility = () => {
          if (stopped) return;
          if (!state.settings.showInEditor) {
            badge.style.display = 'none';
            stopTimer();
            return;
          }
          badge.style.display = '';
          update();
          if (timer === null) {
            timer = window.setInterval(() => {
              if (!badge.isConnected) {
                stop();
                return;
              }
              update();
            }, 1000);
          }
        };

        state.listeners.add(syncVisibility);
        badge.addEventListener('blinko:unmount', stop, { once: true });
        activeCleanups.add(stop);
        syncVisibility();
        return badge;
      },
    });
  },

  renderSettings(ctx) {
    return <WordStatsSettingsPanel ctx={ctx} />;
  },
};

export function applyWordStatsSettings(
  ctx: BlinkoPluginContext,
  next: WordStatsSettings,
): void {
  const state = getSettingsState(ctx);
  state.settings = next;
  notifySettingsChanged(state);
}
