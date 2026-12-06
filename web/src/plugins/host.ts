import { makeAutoObservable, runInAction } from 'mobx';
import { BlinkoApiError } from '../generated';
import { nativeClient } from '../upstream-api/client';
import { RootStore } from '../upstream/store/root';
import { PluginApiStore } from '../upstream/store/plugin/pluginApiStore';
import { ToastPlugin } from '../upstream/store/module/Toast/Toast';
import { wordStatsPlugin } from './builtins/wordStats';
import { noteTemplatesPlugin } from './builtins/noteTemplates';
import {
  BUILTIN_THEMES,
  DeclarativeThemeManifest,
  applyThemeManifest,
  clearAppliedTheme,
  validateThemeManifest,
} from './themes';
import type {
  BlinkoPluginContext,
  BlinkoPluginDefinition,
  PluginPermission,
} from './types';

const HOST_PLUGIN_ID = 'blinko.host';
const HOST_ENABLED_KEY = 'enabled';
const THEMES_PLUGIN_ID = 'blinko.themes';
const THEMES_ACTIVE_KEY = 'active';
const THEMES_CUSTOM_KEY = 'custom';

async function getDocOrNull<T>(pluginId: string, docKey: string): Promise<T | null> {
  try {
    const doc = await nativeClient().getPluginDocument(pluginId, docKey);
    return (doc.content as T) ?? null;
  } catch (error) {
    if (error instanceof BlinkoApiError && error.status === 404) {
      return null;
    }
    throw error;
  }
}

export class PluginHost {
  readonly definitions: Map<string, BlinkoPluginDefinition> = new Map();
  enabledMap: Record<string, boolean> = {};
  pluginErrors: Record<string, string> = {};
  customThemes: DeclarativeThemeManifest[] = [];
  activeThemeId: string = 'default';
  loadState: 'idle' | 'loading' | 'ready' | 'error' = 'idle';
  loadError: string | null = null;

  private disposers: Map<string, Array<() => void>> = new Map();
  private contexts: Map<string, BlinkoPluginContext> = new Map();
  private activeTokens: Map<string, number> = new Map();
  private initializedForUser: string | null = null;
  private lifecycleEpoch = 0;
  private nextActivationToken = 0;
  private enabledMutationQueue: Promise<void> = Promise.resolve();
  private customThemeMutationQueue: Promise<void> = Promise.resolve();

  constructor() {
    // Keep internal lifecycle maps/counters non-observable so MobX never clones
    // disposer arrays or tracks imperative cleanup bookkeeping.
    makeAutoObservable<
      PluginHost,
      | 'disposers'
      | 'contexts'
      | 'activeTokens'
      | 'initializedForUser'
      | 'lifecycleEpoch'
      | 'nextActivationToken'
      | 'enabledMutationQueue'
      | 'customThemeMutationQueue'
    >(this, {
      definitions: false,
      disposers: false,
      contexts: false,
      activeTokens: false,
      initializedForUser: false,
      lifecycleEpoch: false,
      nextActivationToken: false,
      enabledMutationQueue: false,
      customThemeMutationQueue: false,
    });
    this.register(wordStatsPlugin);
    this.register(noteTemplatesPlugin);
  }

  register(def: BlinkoPluginDefinition): void {
    this.definitions.set(def.manifest.id, def);
    if (!(def.manifest.id in this.enabledMap)) {
      this.enabledMap[def.manifest.id] = Boolean(def.manifest.defaultEnabled);
    }
  }

  get list(): BlinkoPluginDefinition[] {
    return Array.from(this.definitions.values());
  }

  get allThemes(): DeclarativeThemeManifest[] {
    return [...BUILTIN_THEMES, ...this.customThemes];
  }

  isEnabled(pluginId: string): boolean {
    return Boolean(this.enabledMap[pluginId]);
  }

  getContext(pluginId: string): BlinkoPluginContext | null {
    return this.contexts.get(pluginId) ?? null;
  }

  private runDisposers(list: Array<() => void>): void {
    const copy = list.splice(0, list.length);
    for (const fn of copy.reverse()) {
      try {
        fn();
      } catch {
        // Isolate disposer errors.
      }
    }
  }

  private buildContext(
    def: BlinkoPluginDefinition,
    activationToken: number,
    disposers: Array<() => void>,
  ): BlinkoPluginContext {
    const pluginId = def.manifest.id;
    const perms = new Set<PluginPermission>(def.manifest.permissions);
    const isCurrent = () => this.activeTokens.get(pluginId) === activationToken;

    const requirePerm = (perm: PluginPermission) => {
      if (!perms.has(perm)) {
        throw new Error(`Plugin "${pluginId}" lacks declared permission "${perm}"`);
      }
    };

    const pluginApi = RootStore.Get(PluginApiStore);
    const toast = RootStore.Get(ToastPlugin);

    const ctx: BlinkoPluginContext = {
      pluginId,
      storage: {
        get: async <T = unknown>(docKey: string): Promise<T | null> => {
          requirePerm('storage:plugin');
          return getDocOrNull<T>(pluginId, docKey);
        },
        set: async (docKey: string, value: unknown): Promise<void> => {
          requirePerm('storage:plugin');
          await nativeClient().upsertPluginDocument(pluginId, docKey, { content: value });
        },
        remove: async (docKey: string): Promise<void> => {
          requirePerm('storage:plugin');
          await nativeClient().deletePluginDocument(pluginId, docKey);
        },
        listKeys: async (): Promise<string[]> => {
          requirePerm('storage:plugin');
          const res = await nativeClient().listPluginDocuments({ plugin_id: pluginId });
          return res.items.map((item) => item.doc_key);
        },
      },
      editor: {
        getText: () => {
          const store = pluginApi.getActiveEditorStore();
          return store?.vditor?.getValue() ?? '';
        },
        insertText: (markdown: string) => {
          requirePerm('editor:write');
          const store = pluginApi.getActiveEditorStore();
          if (!store) return false;
          store.insertMarkdown(markdown);
          return true;
        },
        replaceText: (markdown: string) => {
          requirePerm('editor:write');
          const store = pluginApi.getActiveEditorStore();
          if (!store) return false;
          store.replaceMarkdown(markdown);
          return true;
        },
      },
      ui: {
        addToolbarIcon: (options) => {
          requirePerm('ui:toolbar');
          if (!isCurrent()) return;
          const scopedName = `${pluginId}:${options.name}`;
          pluginApi.addToolBarIcon({ ...options, name: scopedName });
          disposers.push(() => pluginApi.removeToolBarIcon(scopedName));
        },
        addEditorFooterSlot: (options) => {
          requirePerm('ui:editor-footer');
          if (!isCurrent()) return;
          const scopedName = `${pluginId}:${options.name}`;
          pluginApi.addEditorFooterSlot({ ...options, name: scopedName });
          disposers.push(() => pluginApi.removeEditorFooterSlot(scopedName));
        },
        addCardFooterSlot: (options) => {
          requirePerm('ui:card-footer');
          if (!isCurrent()) return;
          const scopedName = `${pluginId}:${options.name}`;
          pluginApi.addCardFooterSlot({ ...options, name: scopedName });
          disposers.push(() => pluginApi.removeCardFooterSlot(scopedName));
        },
        addRightClickMenu: (options) => {
          requirePerm('ui:context-menu');
          if (!isCurrent()) return;
          const scopedName = `${pluginId}:${options.name}`;
          pluginApi.addRightClickMenu({ ...options, name: scopedName });
          disposers.push(() => pluginApi.removeRightClickMenu(scopedName));
        },
        showDialog: (options) => {
          requirePerm('ui:dialog');
          if (!isCurrent()) return;
          pluginApi.showDialog(options);
        },
        closeDialog: () => {
          pluginApi.closeDialog();
        },
        closeToolbarContent: (name) => {
          pluginApi.closeToolBarContent(`${pluginId}:${name}`);
        },
        toastSuccess: (message) => toast.success(message),
        toastError: (message) => toast.error(message),
      },
      onDispose: (cleanup) => {
        if (!isCurrent()) {
          try {
            cleanup();
          } catch {
            // Isolate cleanup errors.
          }
          return;
        }
        disposers.push(cleanup);
      },
    };

    this.contexts.set(pluginId, ctx);
    return ctx;
  }

  private async activatePlugin(pluginId: string, expectedEpoch: number): Promise<void> {
    const def = this.definitions.get(pluginId);
    if (!def) return;
    await this.deactivatePlugin(pluginId);
    if (this.lifecycleEpoch !== expectedEpoch) return;

    const activationToken = ++this.nextActivationToken;
    const localDisposers: Array<() => void> = [];
    this.activeTokens.set(pluginId, activationToken);
    this.disposers.set(pluginId, localDisposers);
    const ctx = this.buildContext(def, activationToken, localDisposers);

    try {
      await def.activate(ctx);
      const stillOwned = this.activeTokens.get(pluginId) === activationToken;
      if (this.lifecycleEpoch !== expectedEpoch || !stillOwned) {
        if (stillOwned) {
          await this.deactivatePlugin(pluginId);
        } else {
          this.runDisposers(localDisposers);
        }
        return;
      }
      runInAction(() => {
        delete this.pluginErrors[pluginId];
      });
    } catch (error) {
      if (this.activeTokens.get(pluginId) === activationToken) {
        await this.deactivatePlugin(pluginId);
        runInAction(() => {
          this.pluginErrors[pluginId] =
            error instanceof Error ? error.message : 'Failed to activate plugin';
        });
      } else {
        this.runDisposers(localDisposers);
      }
    }
  }

  private async deactivatePlugin(pluginId: string): Promise<void> {
    const def = this.definitions.get(pluginId);
    const hadActive =
      this.activeTokens.has(pluginId) ||
      this.disposers.has(pluginId) ||
      this.contexts.has(pluginId);
    this.activeTokens.delete(pluginId);
    const list = this.disposers.get(pluginId);
    this.disposers.delete(pluginId);
    this.contexts.delete(pluginId);
    if (list) {
      this.runDisposers(list);
    }
    if (hadActive) {
      try {
        await def?.deactivate?.();
      } catch {
        // Isolate cleanup errors.
      }
    }
  }

  async initialize(userKey: string): Promise<void> {
    if (this.initializedForUser === userKey && this.loadState === 'ready') {
      return;
    }
    await this.reset();
    const epoch = ++this.lifecycleEpoch;
    runInAction(() => {
      this.loadState = 'loading';
      this.loadError = null;
    });

    try {
      const [savedEnabled, savedActiveTheme, savedCustomThemes] = await Promise.all([
        getDocOrNull<Record<string, boolean>>(HOST_PLUGIN_ID, HOST_ENABLED_KEY),
        getDocOrNull<{ themeId?: string }>(THEMES_PLUGIN_ID, THEMES_ACTIVE_KEY),
        getDocOrNull<{ items?: unknown[] }>(THEMES_PLUGIN_ID, THEMES_CUSTOM_KEY),
      ]);
      if (this.lifecycleEpoch !== epoch) return;

      const nextEnabled: Record<string, boolean> = {};
      for (const def of this.definitions.values()) {
        const id = def.manifest.id;
        nextEnabled[id] =
          savedEnabled && typeof savedEnabled[id] === 'boolean'
            ? savedEnabled[id]
            : Boolean(def.manifest.defaultEnabled);
      }

      const validCustom: DeclarativeThemeManifest[] = [];
      if (savedCustomThemes && Array.isArray(savedCustomThemes.items)) {
        for (const candidate of savedCustomThemes.items) {
          const res = validateThemeManifest(candidate);
          if (res.ok && res.theme && !BUILTIN_THEMES.some((b) => b.id === res.theme!.id)) {
            validCustom.push(res.theme);
          }
        }
      }

      const requestedThemeId =
        typeof savedActiveTheme?.themeId === 'string' ? savedActiveTheme.themeId : 'default';

      runInAction(() => {
        this.enabledMap = nextEnabled;
        this.customThemes = validCustom;
        this.activeThemeId = requestedThemeId;
      });

      this.applyActiveThemeLocally();

      for (const def of this.definitions.values()) {
        if (this.lifecycleEpoch !== epoch) return;
        if (nextEnabled[def.manifest.id]) {
          await this.activatePlugin(def.manifest.id, epoch);
        }
      }
      if (this.lifecycleEpoch !== epoch) return;

      runInAction(() => {
        this.initializedForUser = userKey;
        this.loadState = 'ready';
      });
    } catch (error) {
      if (this.lifecycleEpoch !== epoch) return;
      runInAction(() => {
        this.loadState = 'error';
        this.loadError = error instanceof Error ? error.message : 'Failed to load plugin host';
      });
    }
  }

  private requireReady(): void {
    if (this.loadState !== 'ready') {
      throw new Error('Plugin settings are not loaded yet. Please retry.');
    }
  }

  async setPluginEnabled(pluginId: string, enabled: boolean): Promise<void> {
    if (!this.definitions.has(pluginId)) return;
    this.requireReady();
    const epoch = this.lifecycleEpoch;
    const run = async (): Promise<void> => {
      if (this.lifecycleEpoch !== epoch || this.loadState !== 'ready') return;
      const next = { ...this.enabledMap, [pluginId]: enabled };
      await nativeClient().upsertPluginDocument(HOST_PLUGIN_ID, HOST_ENABLED_KEY, {
        content: next,
      });
      if (this.lifecycleEpoch !== epoch) return;
      runInAction(() => {
        this.enabledMap = next;
      });
      if (enabled) {
        await this.activatePlugin(pluginId, epoch);
      } else {
        await this.deactivatePlugin(pluginId);
      }
    };

    const queued = this.enabledMutationQueue.then(run, run);
    this.enabledMutationQueue = queued.then(
      () => undefined,
      () => undefined,
    );
    return queued;
  }

  ensureSettingsContext(pluginId: string): BlinkoPluginContext | null {
    return this.contexts.get(pluginId) ?? null;
  }

  private applyActiveThemeLocally(): void {
    const found = this.allThemes.find((t) => t.id === this.activeThemeId) ?? BUILTIN_THEMES[0];
    if (!found || found.id === 'default') {
      clearAppliedTheme();
      return;
    }
    try {
      applyThemeManifest(found);
    } catch {
      clearAppliedTheme();
    }
  }

  async selectTheme(themeId: string): Promise<void> {
    this.requireReady();
    const epoch = this.lifecycleEpoch;
    const found = this.allThemes.find((t) => t.id === themeId);
    if (!found) {
      throw new Error(`Unknown theme: ${themeId}`);
    }
    await nativeClient().upsertPluginDocument(THEMES_PLUGIN_ID, THEMES_ACTIVE_KEY, {
      content: { themeId: found.id },
    });
    if (this.lifecycleEpoch !== epoch) return;
    runInAction(() => {
      this.activeThemeId = found.id;
    });
    this.applyActiveThemeLocally();
  }

  async saveCustomTheme(rawJson: string): Promise<DeclarativeThemeManifest> {
    this.requireReady();
    const epoch = this.lifecycleEpoch;
    let parsed: unknown;
    try {
      parsed = JSON.parse(rawJson);
    } catch {
      throw new Error('Theme must be valid JSON');
    }
    const check = validateThemeManifest(parsed);
    if (!check.ok || !check.theme) {
      throw new Error(check.errors.join('; '));
    }
    const theme = check.theme;
    if (BUILTIN_THEMES.some((b) => b.id === theme.id)) {
      throw new Error(`Cannot overwrite built-in theme id "${theme.id}"`);
    }

    const run = async (): Promise<DeclarativeThemeManifest> => {
      if (this.lifecycleEpoch !== epoch || this.loadState !== 'ready') return theme;
      const next = [
        ...this.customThemes.filter((t) => t.id !== theme.id),
        theme,
      ];
      await nativeClient().upsertPluginDocument(THEMES_PLUGIN_ID, THEMES_CUSTOM_KEY, {
        content: { items: next },
      });
      if (this.lifecycleEpoch !== epoch) return theme;
      runInAction(() => {
        this.customThemes = next;
      });
      await this.selectTheme(theme.id);
      return theme;
    };

    const queued = this.customThemeMutationQueue.then(run, run);
    this.customThemeMutationQueue = queued.then(
      () => undefined,
      () => undefined,
    );
    return queued;
  }

  async deleteCustomTheme(themeId: string): Promise<void> {
    this.requireReady();
    const epoch = this.lifecycleEpoch;
    const run = async (): Promise<void> => {
      if (this.lifecycleEpoch !== epoch || this.loadState !== 'ready') return;
      const next = this.customThemes.filter((t) => t.id !== themeId);
      await nativeClient().upsertPluginDocument(THEMES_PLUGIN_ID, THEMES_CUSTOM_KEY, {
        content: { items: next },
      });
      if (this.lifecycleEpoch !== epoch) return;
      runInAction(() => {
        this.customThemes = next;
      });
      if (this.activeThemeId === themeId) {
        await this.selectTheme('default');
      }
    };

    const queued = this.customThemeMutationQueue.then(run, run);
    this.customThemeMutationQueue = queued.then(
      () => undefined,
      () => undefined,
    );
    return queued;
  }

  async reset(): Promise<void> {
    ++this.lifecycleEpoch;
    for (const id of Array.from(this.definitions.keys())) {
      await this.deactivatePlugin(id);
    }
    clearAppliedTheme();
    const defaults: Record<string, boolean> = {};
    for (const def of this.definitions.values()) {
      defaults[def.manifest.id] = Boolean(def.manifest.defaultEnabled);
    }
    runInAction(() => {
      this.initializedForUser = null;
      this.enabledMap = defaults;
      this.activeThemeId = 'default';
      this.customThemes = [];
      this.pluginErrors = {};
      this.loadState = 'idle';
      this.loadError = null;
    });
  }
}

export const pluginHost = new PluginHost();
