# Reblinko Plugin & Theme Development Guide (v1)

Reblinko ships a capability-scoped frontend plugin runtime (`PluginHost`), a cross-engine per-account storage API (`/api/v2/plugins/*`), and a safe declarative JSON/CSS theme system.

## Security Model

Unlike legacy SystemJS remote script loading, Plugin System v1 follows three strict boundaries:

1. **No remote unreviewed script execution** — plugins are compiled into the trusted frontend bundle and registered explicitly with `PluginHost`.
2. **Capability-scoped context (`BlinkoPluginContext`)** — a plugin only receives APIs matching the `permissions` declared in its manifest. It never receives raw session tokens, `UserStore`, or unrestricted `localStorage`.
3. **Deterministic lifecycle cleanup** — every UI slot, menu item, and custom disposer registered via `ctx` is automatically unregistered when the plugin is disabled or the user signs out (zero page reload required).

## Writing a Plugin (`BlinkoPluginDefinition`)

Plugins live in `web/src/plugins/builtins/` and implement `BlinkoPluginDefinition` (`web/src/plugins/types.ts`):

```tsx
import type { BlinkoPluginDefinition } from '../types';

export const myPlugin: BlinkoPluginDefinition = {
  manifest: {
    id: 'blinko.my-extension',
    name: 'My Extension',
    version: '1.0.0',
    description: 'Adds a helpful toolbar button.',
    author: 'Your Name',
    icon: 'tabler:sparkles',
    permissions: ['ui:toolbar', 'editor:write', 'storage:plugin'],
    defaultEnabled: false,
    hasSettings: true,
  },

  async activate(ctx) {
    const saved = await ctx.storage.get<{ prefix?: string }>('settings');
    const prefix = saved?.prefix ?? '✨ ';

    ctx.ui.addToolbarIcon({
      name: 'insert-sparkle',
      icon: 'tabler:sparkles',
      tooltip: 'Insert prefix',
      onClick: () => {
        ctx.editor.insertText(prefix);
      },
    });
  },

  renderSettings(ctx) {
    return <div>Custom settings panel backed by ctx.storage</div>;
  },
};
```

Register your definition in `web/src/plugins/host.ts` (`this.register(myPlugin)`).

### Available Permissions

| Permission | Grants access to |
|---|---|
| `ui:toolbar` | `ctx.ui.addToolbarIcon(...)` |
| `ui:editor-footer` | `ctx.ui.addEditorFooterSlot(...)` |
| `ui:card-footer` | `ctx.ui.addCardFooterSlot(...)` |
| `ui:context-menu` | `ctx.ui.addRightClickMenu(...)` |
| `ui:dialog` | `ctx.ui.showDialog(...)` |
| `editor:write` | `ctx.editor.insertText(...)`, `ctx.editor.replaceText(...)` |
| `storage:plugin` | `ctx.storage.{get,set,remove,listKeys}` |

## Scoped Plugin Document Storage API (`/api/v2/plugins/*`)

Every plugin's `ctx.storage` calls the native REST API backed by the `plugin_documents` table on both PostgreSQL and SQLite (and included in cross-engine snapshots):

- `GET /api/v2/plugins/documents?plugin_id=<id>` — list document keys for the authenticated account
- `GET /api/v2/plugins/{plugin_id}/documents/{doc_key}` — read a single JSON document
- `PUT /api/v2/plugins/{plugin_id}/documents/{doc_key}` — upsert `{ "content": <json> }`
- `DELETE /api/v2/plugins/{plugin_id}/documents/{doc_key}` — delete a document
- `DELETE /api/v2/plugins/{plugin_id}/documents` — purge all documents for a plugin

### Validation & Quotas

- `plugin_id`: 1..=64 chars matching `^[a-z0-9][a-z0-9._-]{0,63}$` (no `..`)
- `doc_key`: 1..=128 chars matching `^[a-zA-Z0-9][a-zA-Z0-9._:-]{0,127}$` (single URL segment, no `/` or `..`)
- Document size limit: **64 KiB** serialized JSON
- Document count limit: **256 documents** per `(account_id, plugin_id)`

## Declarative JSON Themes

Users can select built-in presets (`Blinko Default`, `Nord Frost`, `Warm Paper`, `Emerald Ink`) or import custom JSON themes in **Settings → Plugins & Themes** (or `/plugin`):

```json
{
  "id": "ocean-slate",
  "name": "Ocean Slate",
  "description": "Cool slate surfaces with sky accents",
  "mode": "dark",
  "tokens": {
    "--background": "#0f172a",
    "--secondbackground": "#020617",
    "--card": "#1e293b",
    "--card-foreground": "#f1f5f9",
    "--foreground": "#f1f5f9",
    "--primary": "#38bdf8",
    "--primary-foreground": "#082f49",
    "--border": "#334155",
    "--radius": "0.75rem"
  }
}
```

### Theme Security Rules

- Only allowlisted CSS custom properties (`ALLOWED_THEME_TOKENS` in `web/src/plugins/themes.ts`) are accepted.
- Values must be valid hex, `rgb()`, `rgba()`, `hsl()`, `hsla()`, or `oklch()` colors (or safe `px`/`rem`/`em` lengths for `--radius` and safe ASCII font names for `--font-family`).
- Raw CSS rules, `url()`, `@import`, `expression()`, `{`, `}`, `;`, and HTML tags are strictly rejected before rendering.
