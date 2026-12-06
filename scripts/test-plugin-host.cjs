const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const ts = require('../web/node_modules/typescript');
const mobx = require('../web/node_modules/mobx');

// Minimal harness to load real web/src/plugins/{host.ts, builtins/*.tsx} with real MobX.
const toolbarEntries = [];
const editorFooterEntries = [];
const cardFooterEntries = [];

const fakePluginApi = {
  addToolBarIcon(opt) {
    const idx = toolbarEntries.findIndex((e) => e.name === opt.name);
    if (idx !== -1) toolbarEntries[idx] = opt;
    else toolbarEntries.push(opt);
  },
  removeToolBarIcon(name) {
    const idx = toolbarEntries.findIndex((e) => e.name === name);
    if (idx !== -1) toolbarEntries.splice(idx, 1);
  },
  addEditorFooterSlot(opt) {
    const idx = editorFooterEntries.findIndex((e) => e.name === opt.name);
    if (idx !== -1) editorFooterEntries[idx] = opt;
    else editorFooterEntries.push(opt);
  },
  removeEditorFooterSlot(name) {
    const idx = editorFooterEntries.findIndex((e) => e.name === name);
    if (idx !== -1) editorFooterEntries.splice(idx, 1);
  },
  addCardFooterSlot(opt) {
    const idx = cardFooterEntries.findIndex((e) => e.name === opt.name);
    if (idx !== -1) cardFooterEntries[idx] = opt;
    else cardFooterEntries.push(opt);
  },
  removeCardFooterSlot(name) {
    const idx = cardFooterEntries.findIndex((e) => e.name === name);
    if (idx !== -1) cardFooterEntries.splice(idx, 1);
  },
  addRightClickMenu() {},
  removeRightClickMenu() {},
  showDialog() {},
  closeDialog() {},
  closeToolBarContent() {},
  getActiveEditorStore() {
    return { vditor: { getValue: () => 'élève à Paris' }, insertMarkdown() {}, replaceMarkdown() {} };
  },
};

const fakeToast = { success() {}, error() {} };
const docs = new Map();
let getHook = null;
let upsertHook = null;

class FakeApiError extends Error {
  constructor(status) {
    super(`HTTP ${status}`);
    this.status = status;
  }
}

const fakeClient = {
  async getPluginDocument(pluginId, docKey) {
    if (getHook) {
      await getHook(pluginId, docKey);
    }
    const key = `${pluginId}/${docKey}`;
    if (!docs.has(key)) throw new FakeApiError(404);
    return { plugin_id: pluginId, doc_key: docKey, content: docs.get(key), updated_at_millis: 1 };
  },
  async upsertPluginDocument(pluginId, docKey, body) {
    if (upsertHook) {
      await upsertHook(pluginId, docKey, body);
    }
    docs.set(`${pluginId}/${docKey}`, structuredClone(body.content));
    return { plugin_id: pluginId, doc_key: docKey, content: body.content, updated_at_millis: 2 };
  },
  async deletePluginDocument(pluginId, docKey) {
    docs.delete(`${pluginId}/${docKey}`);
  },
  async listPluginDocuments() {
    return { items: [] };
  },
};

// Minimal fake DOM + interval tracker for testing builtin plugins without jsdom.
let nextTimerId = 1;
const activeTimers = new Map();
const fakeWindow = {
  setInterval(fn, ms) {
    const id = nextTimerId++;
    activeTimers.set(id, { fn, ms });
    return id;
  },
  clearInterval(id) {
    activeTimers.delete(id);
  },
};

function makeFakeElement(tag) {
  const listeners = new Map();
  return {
    tagName: tag.toUpperCase(),
    className: '',
    textContent: '',
    style: {},
    type: '',
    isConnected: false,
    children: [],
    appendChild(child) {
      this.children.push(child);
      return child;
    },
    addEventListener(type, fn, opts) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push({ fn, once: Boolean(opts && opts.once) });
    },
    removeEventListener(type, fn) {
      const list = listeners.get(type);
      if (!list) return;
      const idx = list.findIndex((item) => item.fn === fn);
      if (idx !== -1) list.splice(idx, 1);
    },
    dispatchEvent(evt) {
      const list = listeners.get(evt.type);
      if (!list) return true;
      for (const item of [...list]) {
        if (item.once) this.removeEventListener(evt.type, item.fn);
        item.fn(evt);
      }
      return true;
    },
  };
}

const fakeDocument = {
  createElement(tag) {
    return makeFakeElement(tag);
  },
};

function loadTsModule(relPath, extraRequire) {
  const src = fs.readFileSync(path.join(__dirname, '..', relPath), 'utf8');
  const transpiled = ts.transpileModule(src, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
      jsx: ts.JsxEmit.ReactJSX,
    },
  }).outputText;

  const mod = { exports: {} };
  vm.runInNewContext(transpiled, {
    exports: mod.exports,
    module: mod,
    require: extraRequire,
    window: fakeWindow,
    document: fakeDocument,
    Event: class FakeEvent {
      constructor(type) {
        this.type = type;
      }
    },
    Promise,
    Map,
    WeakMap,
    Set,
    Array,
    Object,
    Error,
    Boolean,
    Number,
    String,
    Math,
    Date,
  });
  return mod.exports;
}

const reactStub = (spec) => {
  if (spec === 'react' || spec === 'react/jsx-runtime') {
    return {
      useState: (v) => [typeof v === 'function' ? v() : v, () => {}],
      useEffect: () => {},
      jsx: () => null,
      jsxs: () => null,
    };
  }
  if (spec === '@heroui/react') {
    return { Button: 'Button', Input: 'Input', Textarea: 'Textarea', Switch: 'Switch' };
  }
  throw new Error(`Unexpected import in builtin test: ${spec}`);
};

const { noteTemplatesPlugin, parseTemplates } = loadTsModule(
  'web/src/plugins/builtins/noteTemplates.tsx',
  reactStub,
);
const { wordStatsPlugin, countWordsAndChars, applyWordStatsSettings } = loadTsModule(
  'web/src/plugins/builtins/wordStats.tsx',
  reactStub,
);

const { PluginHost } = loadTsModule('web/src/plugins/host.ts', (spec) => {
  if (spec === 'mobx') return mobx;
  if (spec === '../generated') return { BlinkoApiError: FakeApiError };
  if (spec === '../upstream-api/client') return { nativeClient: () => fakeClient };
  if (spec === '../upstream/store/root') {
    return {
      RootStore: {
        Get(cls) {
          return cls === 'PluginApiStore' ? fakePluginApi : fakeToast;
        },
      },
    };
  }
  if (spec === '../upstream/store/plugin/pluginApiStore') return { PluginApiStore: 'PluginApiStore' };
  if (spec === '../upstream/store/module/Toast/Toast') return { ToastPlugin: 'ToastPlugin' };
  if (spec === './builtins/wordStats') return { wordStatsPlugin };
  if (spec === './builtins/noteTemplates') return { noteTemplatesPlugin };
  if (spec === './themes') {
    return {
      BUILTIN_THEMES: [{ id: 'default', name: 'Default', tokens: {} }],
      applyThemeManifest() {},
      clearAppliedTheme() {},
      validateThemeManifest: (candidate) =>
        candidate && candidate.id ? { ok: true, theme: candidate, errors: [] } : { ok: false, errors: ['invalid'] },
    };
  }
  throw new Error(`Unexpected import in host.ts test: ${spec}`);
});

(async () => {
  // Test 1 (P1): Disabling a plugin runs ALL disposers and removes all UI slots despite MobX wrapping PluginHost
  {
    const host = new PluginHost();
    docs.set('blinko.host/enabled', {
      'blinko.word-stats': false,
      'blinko.note-templates': false,
    });
    let disposedCount = 0;
    let deactivateCount = 0;

    host.register({
      manifest: {
        id: 'blinko.test-disposer',
        name: 'Disposer Test',
        version: '1.0.0',
        description: '',
        author: 'Test',
        icon: 'x',
        permissions: ['ui:toolbar', 'ui:editor-footer', 'ui:card-footer'],
        defaultEnabled: true,
      },
      activate(ctx) {
        ctx.ui.addToolbarIcon({ name: 'btn', icon: 'x', tooltip: 'x' });
        ctx.ui.addEditorFooterSlot({ name: 'ed', content: () => makeFakeElement('span') });
        ctx.ui.addCardFooterSlot({ name: 'card', content: () => makeFakeElement('span') });
        ctx.onDispose(() => {
          disposedCount += 1;
        });
      },
      deactivate() {
        deactivateCount += 1;
      },
    });

    await host.initialize('user-1');
    assert.deepEqual(toolbarEntries.map((e) => e.name), ['blinko.test-disposer:btn']);
    assert.deepEqual(editorFooterEntries.map((e) => e.name), ['blinko.test-disposer:ed']);
    assert.deepEqual(cardFooterEntries.map((e) => e.name), ['blinko.test-disposer:card']);
    assert.ok(host.getContext('blinko.test-disposer'));

    await host.setPluginEnabled('blinko.test-disposer', false);
    assert.deepEqual(toolbarEntries, [], 'toolbar icon must be removed on disable');
    assert.deepEqual(editorFooterEntries, [], 'editor footer slot must be removed on disable');
    assert.deepEqual(cardFooterEntries, [], 'card footer slot must be removed on disable');
    assert.equal(disposedCount, 1, 'onDispose callback must run on disable');
    assert.equal(deactivateCount, 1, 'deactivate hook must run on disable');
    assert.equal(host.getContext('blinko.test-disposer'), null);
    await host.reset();
  }

  // Test 2 (P2): Stale activation from previous session must NOT tear down new session's plugin
  {
    const host = new PluginHost();
    docs.set('blinko.host/enabled', {
      'blinko.word-stats': false,
      'blinko.note-templates': false,
    });
    let releaseFirstActivation;
    let activationIndex = 0;
    let raceDeactivateCount = 0;
    host.register({
      manifest: {
        id: 'blinko.test-race',
        name: 'Race Test',
        version: '1.0.0',
        description: '',
        author: 'Test',
        icon: 'x',
        permissions: ['ui:toolbar'],
        defaultEnabled: true,
      },
      async activate(ctx) {
        const idx = ++activationIndex;
        if (idx === 1) {
          await new Promise((resolve) => {
            releaseFirstActivation = resolve;
          });
          ctx.ui.addToolbarIcon({ name: 'stale', icon: 'x', tooltip: 'stale' });
        } else {
          ctx.ui.addToolbarIcon({ name: 'fresh', icon: 'x', tooltip: 'fresh' });
        }
      },
      deactivate() {
        raceDeactivateCount += 1;
      },
    });

    const initUser1 = host.initialize('user-race-1');
    await new Promise((r) => setTimeout(r, 10));
    await host.initialize('user-race-2');
    assert.deepEqual(toolbarEntries.map((e) => e.name), ['blinko.test-race:fresh']);
    const user2Ctx = host.getContext('blinko.test-race');
    assert.ok(user2Ctx);
    const deactivationsBeforeRelease = raceDeactivateCount;

    releaseFirstActivation();
    await initUser1;

    assert.deepEqual(
      toolbarEntries.map((e) => e.name),
      ['blinko.test-race:fresh'],
      'stale activation must not add icons or remove user-2 icons',
    );
    assert.equal(host.getContext('blinko.test-race'), user2Ctx);
    assert.equal(raceDeactivateCount, deactivationsBeforeRelease);
    await host.reset();
  }

  // Test 3 (P1): noteTemplatesPlugin per-activation cache isolation across account switch
  {
    let releaseAccountA;
    let pickerB = null;
    const ctxA = {
      pluginId: 'blinko.note-templates',
      storage: {
        get: () =>
          new Promise((resolve) => {
            releaseAccountA = () =>
              resolve({ items: [{ id: 'a1', title: 'Account A Secret', body: 'SECRET-A' }] });
          }),
        set: async () => {},
        remove: async () => {},
        listKeys: async () => [],
      },
      editor: { getText: () => '', insertText: () => true, replaceText: () => true },
      ui: {
        addToolbarIcon() {},
        addEditorFooterSlot() {},
        addCardFooterSlot() {},
        addRightClickMenu() {},
        showDialog() {},
        closeDialog() {},
        closeToolbarContent() {},
        toastSuccess() {},
        toastError() {},
      },
      onDispose() {},
    };
    const ctxB = {
      ...ctxA,
      storage: {
        ...ctxA.storage,
        get: async () => ({ items: [{ id: 'b1', title: 'Account B Safe', body: 'SAFE-B' }] }),
      },
      ui: {
        ...ctxA.ui,
        addToolbarIcon(opt) {
          pickerB = opt.content;
        },
      },
    };

    const actA = noteTemplatesPlugin.activate(ctxA);
    await noteTemplatesPlugin.activate(ctxB);
    // Account A's slow storage read completes AFTER Account B is active
    releaseAccountA();
    await actA;

    assert.ok(pickerB, 'Account B toolbar picker should be registered');
    const domB = pickerB();
    const buttonTitles = domB.children.filter((el) => el.tagName === 'BUTTON').map((el) => el.textContent);
    assert.deepEqual(
      buttonTitles,
      ['Account B Safe'],
      'Account A delayed load must never overwrite Account B template picker',
    );
  }

  // Test 4 (P2): Concurrent setPluginEnabled calls serialize and do not clobber each other
  {
    const host = new PluginHost();
    docs.clear();
    docs.set('blinko.host/enabled', {
      'blinko.word-stats': true,
      'blinko.note-templates': true,
    });
    await host.initialize('user-serial');

    let inFlight = 0;
    let maxInFlight = 0;
    const writeLog = [];
    upsertHook = async (pluginId, docKey, body) => {
      if (pluginId === 'blinko.host' && docKey === 'enabled') {
        inFlight += 1;
        maxInFlight = Math.max(maxInFlight, inFlight);
        writeLog.push(structuredClone(body.content));
        await new Promise((r) => setTimeout(r, 15));
        inFlight -= 1;
      }
    };

    const p1 = host.setPluginEnabled('blinko.word-stats', false);
    const p2 = host.setPluginEnabled('blinko.note-templates', false);
    await Promise.all([p1, p2]);

    assert.equal(maxInFlight, 1, 'enabledMap writes must be strictly serialized');
    assert.deepEqual(writeLog, [
      { 'blinko.word-stats': false, 'blinko.note-templates': true },
      { 'blinko.word-stats': false, 'blinko.note-templates': false },
    ]);
    assert.deepEqual(docs.get('blinko.host/enabled'), {
      'blinko.word-stats': false,
      'blinko.note-templates': false,
    });

    // Also verify a failed mutation does not poison the queue or leak uncommitted state
    let failOnce = true;
    upsertHook = async (pluginId, docKey) => {
      if (pluginId === 'blinko.host' && docKey === 'enabled' && failOnce) {
        failOnce = false;
        throw new Error('transient network error');
      }
    };
    const pFail = host.setPluginEnabled('blinko.word-stats', true).catch((e) => e);
    const pNext = host.setPluginEnabled('blinko.note-templates', true);
    const [err] = await Promise.all([pFail, pNext]);
    assert.ok(err instanceof Error);
    assert.deepEqual(docs.get('blinko.host/enabled'), {
      'blinko.word-stats': false,
      'blinko.note-templates': true,
    });

    upsertHook = null;
    await host.reset();
  }

  // Test 5 (P2): wordStats editor footer timer cleans up immediately on unmount (<1s) and when detached
  {
    activeTimers.clear();
    let editorSlot = null;
    const disposers = [];
    const ctx = {
      pluginId: 'blinko.word-stats',
      storage: {
        get: async () => null,
        set: async () => {},
        remove: async () => {},
        listKeys: async () => [],
      },
      editor: { getText: () => 'hello world', insertText: () => true, replaceText: () => true },
      ui: {
        addToolbarIcon() {},
        addEditorFooterSlot(opt) {
          editorSlot = opt;
        },
        addCardFooterSlot() {},
        addRightClickMenu() {},
        showDialog() {},
        closeDialog() {},
        closeToolbarContent() {},
        toastSuccess() {},
        toastError() {},
      },
      onDispose(fn) {
        disposers.push(fn);
      },
    };
    await wordStatsPlugin.activate(ctx);
    assert.ok(editorSlot);

    // Case A: Editor unmounts immediately via PluginRender blinko:unmount event before 1s tick
    const badgeA = editorSlot.content();
    assert.equal(activeTimers.size, 1);
    badgeA.dispatchEvent({ type: 'blinko:unmount' });
    assert.equal(activeTimers.size, 0, 'timer must be cleared immediately on blinko:unmount');

    // Case B: Editor removed without blinko:unmount before first 1s tick (isConnected === false)
    const badgeB = editorSlot.content();
    assert.equal(activeTimers.size, 1);
    badgeB.isConnected = false;
    for (const entry of Array.from(activeTimers.values())) {
      entry.fn();
    }
    assert.equal(activeTimers.size, 0, 'detached badge must self-clear timer on first tick');

    for (const fn of disposers) fn();
  }

  // Test 6 (P2): Unicode word counting (French accents, German, NFD, Cyrillic, mixed CJK)
  {
    assert.equal(countWordsAndChars('élève').words, 1);
    assert.equal(countWordsAndChars('à').words, 1);
    assert.equal(countWordsAndChars("L'élève va à l'école").words, 4);
    assert.equal(countWordsAndChars('e\u0301le\u0300ve').words, 1);
    assert.equal(countWordsAndChars('Straße über Äpfel').words, 3);
    assert.equal(countWordsAndChars('привет мир').words, 2);
    assert.equal(countWordsAndChars('你好 élève à Paris 2026').words, 6);
    assert.equal(countWordsAndChars('   ---   ').words, 0);
  }

  // Test 7 (P1 + P2): Mutations are rejected when loadState !== 'ready', protecting server customThemes & enabledMap
  {
    const host = new PluginHost();
    docs.clear();
    const existingCustom = { items: [{ id: 'saved-theme', name: 'Saved', tokens: {} }] };
    const existingEnabled = { 'blinko.word-stats': false, 'blinko.note-templates': true };
    docs.set('blinko.themes/custom', existingCustom);
    docs.set('blinko.host/enabled', existingEnabled);

    getHook = async () => {
      throw new Error('temporary network failure');
    };
    await host.initialize('user-err');
    getHook = null;

    assert.equal(host.loadState, 'error');
    await assert.rejects(
      () => host.saveCustomTheme(JSON.stringify({ id: 'new-theme', name: 'New', tokens: {} })),
      /not loaded yet/,
    );
    await assert.rejects(() => host.deleteCustomTheme('saved-theme'), /not loaded yet/);
    await assert.rejects(() => host.selectTheme('default'), /not loaded yet/);
    await assert.rejects(() => host.setPluginEnabled('blinko.note-templates', false), /not loaded yet/);

    assert.deepEqual(
      docs.get('blinko.themes/custom'),
      existingCustom,
      'failed load must never allow overwriting server customThemes',
    );
    assert.deepEqual(
      docs.get('blinko.host/enabled'),
      existingEnabled,
      'failed load must never allow overwriting server enabledMap',
    );
    await host.reset();
  }

  // Test 8 (P2): Deleting all templates preserves empty array instead of resurrecting defaults
  {
    assert.equal(parseTemplates(null).length, 3, 'missing document falls back to default templates');
    assert.deepEqual(parseTemplates({ items: [] }), [], 'explicitly saved empty list stays empty');

    let emptyPicker = null;
    await noteTemplatesPlugin.activate({
      pluginId: 'blinko.note-templates',
      storage: {
        get: async () => ({ items: [] }),
        set: async () => {},
        remove: async () => {},
        listKeys: async () => [],
      },
      editor: { getText: () => '', insertText: () => true, replaceText: () => true },
      ui: {
        addToolbarIcon(opt) {
          emptyPicker = opt.content;
        },
        addEditorFooterSlot() {},
        addCardFooterSlot() {},
        addRightClickMenu() {},
        showDialog() {},
        closeDialog() {},
        closeToolbarContent() {},
        toastSuccess() {},
        toastError() {},
      },
      onDispose() {},
    });
    assert.ok(emptyPicker);
    const dom = emptyPicker();
    assert.equal(dom.children.filter((el) => el.tagName === 'BUTTON').length, 0);
    assert.ok(dom.children.some((el) => el.textContent === 'No templates configured'));
  }

  // Test 9 (P2): Toggling wordStats showInEditor updates already-mounted editor badge & timer live
  {
    activeTimers.clear();
    let editorSlot = null;
    const disposers = [];
    const ctx = {
      pluginId: 'blinko.word-stats',
      storage: {
        get: async () => ({ wpm: 220, showReadingTime: true, showOnCards: true, showInEditor: false }),
        set: async () => {},
        remove: async () => {},
        listKeys: async () => [],
      },
      editor: { getText: () => 'hello world', insertText: () => true, replaceText: () => true },
      ui: {
        addToolbarIcon() {},
        addEditorFooterSlot(opt) {
          editorSlot = opt;
        },
        addCardFooterSlot() {},
        addRightClickMenu() {},
        showDialog() {},
        closeDialog() {},
        closeToolbarContent() {},
        toastSuccess() {},
        toastError() {},
      },
      onDispose(fn) {
        disposers.push(fn);
      },
    };
    await wordStatsPlugin.activate(ctx);
    const badge = editorSlot.content();
    badge.isConnected = true;
    assert.equal(badge.style.display, 'none', 'initially hidden when showInEditor=false');
    assert.equal(activeTimers.size, 0, 'no timer started while hidden');

    // Toggle ON while editor is already mounted
    applyWordStatsSettings(ctx, { wpm: 220, showReadingTime: true, showOnCards: true, showInEditor: true });
    assert.equal(badge.style.display, '', 'badge becomes visible live');
    assert.ok(badge.textContent.includes('2 words'));
    assert.equal(activeTimers.size, 1, 'timer starts when toggled ON');

    // Toggle OFF while editor is still mounted
    applyWordStatsSettings(ctx, { wpm: 220, showReadingTime: true, showOnCards: true, showInEditor: false });
    assert.equal(badge.style.display, 'none', 'badge hides live');
    assert.equal(activeTimers.size, 0, 'timer stops immediately when toggled OFF');

    for (const fn of disposers) fn();
  }

  console.log('PluginHost + builtins regression tests passed (9/9)');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
