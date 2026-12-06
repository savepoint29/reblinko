import { useEffect, useState } from 'react';
import { observer } from 'mobx-react-lite';
import {
  Button,
  Card,
  CardBody,
  Chip,
  Switch,
  Tab,
  Tabs,
  Textarea,
} from '@heroui/react';
import { Icon } from '@/components/Common/Iconify/icons';
import { RootStore } from '@/store';
import { DialogStandaloneStore } from '@/store/module/DialogStandalone';
import { ToastPlugin } from '@/store/module/Toast/Toast';
import { UserStore } from '@/store/user';
import { pluginHost } from '../../../plugins/host';
import { BUILTIN_THEMES, DeclarativeThemeManifest } from '../../../plugins/themes';
import type { BlinkoPluginDefinition } from '../../../plugins/types';

const SAMPLE_CUSTOM_THEME = JSON.stringify(
  {
    id: 'ocean-slate',
    name: 'Ocean Slate',
    description: 'Custom declarative palette example',
    mode: 'dark',
    tokens: {
      '--background': '#0f172a',
      '--secondbackground': '#020617',
      '--card': '#1e293b',
      '--card-foreground': '#f1f5f9',
      '--foreground': '#f1f5f9',
      '--primary': '#38bdf8',
      '--primary-foreground': '#082f49',
      '--border': '#334155',
      '--radius': '0.75rem',
    },
  },
  null,
  2,
);

const ThemePreviewCard = ({
  theme,
  active,
  builtin,
  busy,
  onSelect,
  onDelete,
}: {
  theme: DeclarativeThemeManifest;
  active: boolean;
  builtin: boolean;
  busy: boolean;
  onSelect: () => void;
  onDelete?: () => void;
}) => {
  const swatches = [
    theme.tokens['--background'] || '#ffffff',
    theme.tokens['--card'] || '#f8fafc',
    theme.tokens['--primary'] || '#f59e0b',
    theme.tokens['--border'] || '#e2e8f0',
  ];

  return (
    <Card
      shadow="none"
      className={`border transition-colors ${active ? 'border-primary bg-primary/5' : 'border-border'}`}
    >
      <CardBody className="flex flex-col gap-3 p-4">
        <div className="flex items-start justify-between gap-2">
          <div>
            <div className="flex items-center gap-2">
              <span className="font-semibold text-sm">{theme.name}</span>
              {active && (
                <Chip size="sm" color="primary" variant="flat">
                  Active
                </Chip>
              )}
              {!builtin && (
                <Chip size="sm" variant="bordered">
                  Custom
                </Chip>
              )}
            </div>
            {theme.description && (
              <p className="mt-1 text-xs text-desc">{theme.description}</p>
            )}
          </div>
          <div className="flex items-center gap-1">
            {swatches.map((color, idx) => (
              <span
                key={idx}
                className="h-4 w-4 rounded-full border border-border"
                style={{ backgroundColor: color }}
              />
            ))}
          </div>
        </div>
        <div className="flex items-center justify-end gap-2">
          {!builtin && onDelete && (
            <Button size="sm" color="danger" variant="light" isDisabled={busy} onPress={onDelete}>
              Delete
            </Button>
          )}
          <Button
            size="sm"
            color={active ? 'default' : 'primary'}
            variant={active ? 'flat' : 'solid'}
            isDisabled={busy || active}
            onPress={onSelect}
          >
            {active ? 'Applied' : 'Apply Theme'}
          </Button>
        </div>
      </CardBody>
    </Card>
  );
};

export const PluginSetting = observer(() => {
  const user = RootStore.Get(UserStore);
  const toast = RootStore.Get(ToastPlugin);
  const [busyIds, setBusyIds] = useState<Record<string, boolean>>({});
  const [themeJson, setThemeJson] = useState<string>(SAMPLE_CUSTOM_THEME);
  const [savingTheme, setSavingTheme] = useState(false);

  const setBusy = (key: string, busy: boolean) => {
    setBusyIds((prev) => {
      if (busy) return { ...prev, [key]: true };
      const next = { ...prev };
      delete next[key];
      return next;
    });
  };

  useEffect(() => {
    if (user.id && pluginHost.loadState === 'idle') {
      void pluginHost.initialize(String(user.id));
    }
  }, [user.id]);

  const togglePlugin = async (def: BlinkoPluginDefinition, nextEnabled: boolean) => {
    setBusy(def.manifest.id, true);
    try {
      await pluginHost.setPluginEnabled(def.manifest.id, nextEnabled);
      toast.success(
        nextEnabled ? `Enabled ${def.manifest.name}` : `Disabled ${def.manifest.name}`,
      );
    } catch (error) {
      toast.error(error instanceof Error ? error.message : 'Failed to update plugin');
    } finally {
      setBusy(def.manifest.id, false);
    }
  };

  const openSettings = (def: BlinkoPluginDefinition) => {
    if (!def.renderSettings) return;
    const ctx = pluginHost.ensureSettingsContext(def.manifest.id);
    if (!ctx) return;
    RootStore.Get(DialogStandaloneStore).setData({
      isOpen: true,
      title: `${def.manifest.name} Settings`,
      size: 'lg',
      content: def.renderSettings(ctx),
    });
  };

  const applyTheme = async (themeId: string) => {
    const key = `theme:${themeId}`;
    setBusy(key, true);
    try {
      await pluginHost.selectTheme(themeId);
      toast.success('Theme applied');
    } catch (error) {
      toast.error(error instanceof Error ? error.message : 'Failed to apply theme');
    } finally {
      setBusy(key, false);
    }
  };

  const saveCustomTheme = async () => {
    setSavingTheme(true);
    try {
      const saved = await pluginHost.saveCustomTheme(themeJson);
      toast.success(`Saved and applied theme "${saved.name}"`);
    } catch (error) {
      toast.error(error instanceof Error ? error.message : 'Invalid theme JSON');
    } finally {
      setSavingTheme(false);
    }
  };

  const deleteCustomTheme = async (themeId: string) => {
    const key = `theme:${themeId}`;
    setBusy(key, true);
    try {
      await pluginHost.deleteCustomTheme(themeId);
      toast.success('Custom theme deleted');
    } catch (error) {
      toast.error(error instanceof Error ? error.message : 'Failed to delete theme');
    } finally {
      setBusy(key, false);
    }
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <div className="flex items-center gap-2">
          <Icon icon="tabler:puzzle" width="22" height="22" />
          <h2 className="text-lg font-bold">Plugins & Declarative Themes</h2>
          <Chip size="sm" variant="flat" color="primary">
            v1
          </Chip>
        </div>
        <p className="text-xs text-desc">
          Built-in capability-scoped extensions and validated JSON/CSS themes stored per account in
          PostgreSQL or SQLite (no remote script execution).
        </p>
      </div>

      {pluginHost.loadState === 'error' && (
        <div className="flex items-center justify-between gap-2 rounded-lg border border-warning bg-warning/10 p-3 text-sm">
          <span>Failed to load plugin state: {pluginHost.loadError}</span>
          <Button
            size="sm"
            variant="flat"
            onPress={() => user.id && void pluginHost.initialize(String(user.id))}
          >
            Retry
          </Button>
        </div>
      )}

      <Tabs aria-label="Plugins and Themes" variant="underlined" color="primary">
        <Tab key="plugins" title="Plugins">
          <div className="grid grid-cols-1 gap-3 pt-2">
            {pluginHost.list.map((def) => {
              const id = def.manifest.id;
              const enabled = pluginHost.isEnabled(id);
              const pluginErr = pluginHost.pluginErrors[id];
              return (
                <Card key={id} shadow="none" className="border border-border">
                  <CardBody className="flex flex-col gap-3 p-4">
                    <div className="flex items-start justify-between gap-4">
                      <div className="flex items-start gap-3">
                        <div className="rounded-lg bg-primary/10 p-2 text-primary">
                          <Icon icon={def.manifest.icon} width="22" height="22" />
                        </div>
                        <div>
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="font-semibold text-sm">{def.manifest.name}</span>
                            <Chip size="sm" variant="flat">
                              v{def.manifest.version}
                            </Chip>
                            <code className="text-[11px] text-desc">{id}</code>
                          </div>
                          <p className="mt-1 text-xs text-desc">{def.manifest.description}</p>
                          <div className="mt-2 flex flex-wrap gap-1">
                            {def.manifest.permissions.map((perm) => (
                              <Chip key={perm} size="sm" variant="bordered" className="text-[11px]">
                                {perm}
                              </Chip>
                            ))}
                          </div>
                        </div>
                      </div>
                      <div className="flex items-center gap-2">
                        {def.manifest.hasSettings && def.renderSettings && (
                          <Button
                            size="sm"
                            variant="flat"
                            isDisabled={
                              pluginHost.loadState !== 'ready' ||
                              !enabled ||
                              Boolean(busyIds[id])
                            }
                            onPress={() => openSettings(def)}
                          >
                            Settings
                          </Button>
                        )}
                        <Switch
                          size="sm"
                          aria-label={`Toggle ${def.manifest.name}`}
                          isDisabled={
                            pluginHost.loadState !== 'ready' || Boolean(busyIds[id])
                          }
                          isSelected={enabled}
                          onValueChange={(val) => void togglePlugin(def, val)}
                        />
                      </div>
                    </div>
                    {pluginErr && (
                      <div className="rounded-md bg-danger/10 px-3 py-1.5 text-xs text-danger">
                        Plugin error: {pluginErr}
                      </div>
                    )}
                  </CardBody>
                </Card>
              );
            })}
          </div>
        </Tab>

        <Tab key="themes" title="Themes">
          <div className="flex flex-col gap-4 pt-2">
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              {pluginHost.allThemes.map((theme) => {
                const isBuiltin = BUILTIN_THEMES.some((b) => b.id === theme.id);
                return (
                  <ThemePreviewCard
                    key={theme.id}
                    theme={theme}
                    active={pluginHost.activeThemeId === theme.id}
                    builtin={isBuiltin}
                    busy={
                      pluginHost.loadState !== 'ready' ||
                      Boolean(busyIds[`theme:${theme.id}`])
                    }
                    onSelect={() => void applyTheme(theme.id)}
                    onDelete={isBuiltin ? undefined : () => void deleteCustomTheme(theme.id)}
                  />
                );
              })}
            </div>

            <Card shadow="none" className="border border-border">
              <CardBody className="flex flex-col gap-3 p-4">
                <div>
                  <div className="font-semibold text-sm">Import / Save Declarative JSON Theme</div>
                  <p className="mt-1 text-xs text-desc">
                    Only allowlisted CSS custom properties (hex, rgb, hsl, oklch, safe radius/font)
                    are accepted; raw CSS rules, <code>url()</code>, and <code>@import</code> are
                    blocked.
                  </p>
                </div>
                <Textarea
                  variant="bordered"
                  minRows={8}
                  classNames={{ input: 'font-mono text-xs' }}
                  aria-label="Custom declarative theme JSON"
                  value={themeJson}
                  onValueChange={setThemeJson}
                />
                <div className="flex justify-end gap-2">
                  <Button
                    size="sm"
                    variant="flat"
                    onPress={() => setThemeJson(SAMPLE_CUSTOM_THEME)}
                  >
                    Load Example
                  </Button>
                  <Button
                    size="sm"
                    color="primary"
                    isLoading={savingTheme}
                    isDisabled={pluginHost.loadState !== 'ready' || savingTheme}
                    onPress={() => void saveCustomTheme()}
                  >
                    Validate & Apply Theme
                  </Button>
                </div>
              </CardBody>
            </Card>
          </div>
        </Tab>
      </Tabs>
    </div>
  );
});