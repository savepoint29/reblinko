import { useEffect, useState } from 'react';
import { Button, Input, Textarea } from '@heroui/react';
import type { BlinkoPluginContext, BlinkoPluginDefinition } from '../types';

export interface NoteTemplateItem {
  id: string;
  title: string;
  body: string;
}

const TEMPLATES_KEY = 'templates';

const DEFAULT_TEMPLATES: NoteTemplateItem[] = [
  {
    id: 'daily-journal',
    title: 'Daily Journal',
    body: '## Daily Log — {{date}}\n\n### Top 3 Priorities\n- [ ] \n- [ ] \n- [ ] \n\n### Notes & Reflections\n\n#daily',
  },
  {
    id: 'meeting-notes',
    title: 'Meeting Notes',
    body: '## Meeting — {{date}}\n\n- **Attendees:** \n- **Goal:** \n\n### Key Decisions\n- \n\n### Action Items\n- [ ] \n\n#meeting',
  },
  {
    id: 'reading-summary',
    title: 'Reading Summary',
    body: '## Reading Note — {{date}}\n\n- **Source:** \n- **Key Takeaway:** \n\n### Highlights\n> \n\n#reading',
  },
];

function renderTemplateVariables(body: string): string {
  const now = new Date();
  const yyyy = now.getFullYear();
  const mm = String(now.getMonth() + 1).padStart(2, '0');
  const dd = String(now.getDate()).padStart(2, '0');
  const hh = String(now.getHours()).padStart(2, '0');
  const min = String(now.getMinutes()).padStart(2, '0');
  return body
    .replaceAll('{{date}}', `${yyyy}-${mm}-${dd}`)
    .replaceAll('{{time}}', `${hh}:${min}`);
}

const MAX_TEMPLATES = 32;

export function parseTemplates(raw: unknown): NoteTemplateItem[] {
  if (!raw || typeof raw !== 'object') return [...DEFAULT_TEMPLATES];
  const items = (raw as { items?: unknown }).items;
  if (!Array.isArray(items)) return [...DEFAULT_TEMPLATES];
  return items
    .filter(
      (item): item is NoteTemplateItem =>
        !!item &&
        typeof item === 'object' &&
        typeof (item as NoteTemplateItem).id === 'string' &&
        typeof (item as NoteTemplateItem).title === 'string' &&
        typeof (item as NoteTemplateItem).body === 'string',
    )
    .slice(0, MAX_TEMPLATES);
}

interface TemplatesState {
  templates: NoteTemplateItem[];
}

const templatesByContext = new WeakMap<BlinkoPluginContext, TemplatesState>();

function getTemplatesState(ctx: BlinkoPluginContext): TemplatesState {
  let state = templatesByContext.get(ctx);
  if (!state) {
    state = { templates: [...DEFAULT_TEMPLATES] };
    templatesByContext.set(ctx, state);
  }
  return state;
}

function NoteTemplatesSettingsPanel({ ctx }: { ctx: BlinkoPluginContext }) {
  const [templates, setTemplates] = useState<NoteTemplateItem[]>(
    () => [...getTemplatesState(ctx).templates],
  );
  const [title, setTitle] = useState('');
  const [body, setBody] = useState('');
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let active = true;
    const state = getTemplatesState(ctx);
    setTemplates([...state.templates]);
    void ctx.storage.get(TEMPLATES_KEY).then((loaded) => {
      if (!active) return;
      const parsed = parseTemplates(loaded);
      state.templates = parsed;
      setTemplates(parsed);
    });
    return () => {
      active = false;
    };
  }, [ctx]);

  const saveAll = async (next: NoteTemplateItem[]): Promise<boolean> => {
    setSaving(true);
    try {
      await ctx.storage.set(TEMPLATES_KEY, { items: next });
      getTemplatesState(ctx).templates = next;
      setTemplates(next);
      ctx.ui.toastSuccess('Templates saved');
      return true;
    } catch (error) {
      ctx.ui.toastError(error instanceof Error ? error.message : 'Failed to save templates');
      return false;
    } finally {
      setSaving(false);
    }
  };

  const addTemplate = async () => {
    const cleanTitle = title.trim();
    const cleanBody = body.trim();
    if (!cleanTitle || !cleanBody) return;
    if (templates.length >= MAX_TEMPLATES) {
      ctx.ui.toastError(`Maximum of ${MAX_TEMPLATES} templates reached`);
      return;
    }
    const next: NoteTemplateItem[] = [
      ...templates,
      {
        id: `tpl-${Date.now()}`,
        title: cleanTitle,
        body: cleanBody,
      },
    ];
    if (await saveAll(next)) {
      setTitle('');
      setBody('');
    }
  };

  const removeTemplate = async (id: string) => {
    const next = templates.filter((item) => item.id !== id);
    await saveAll(next);
  };

  const atLimit = templates.length >= MAX_TEMPLATES;

  return (
    <div className="flex flex-col gap-4 py-2">
      <div className="text-xs text-desc">
        Supports <code>{'{{date}}'}</code> and <code>{'{{time}}'}</code> placeholders when inserted from the editor toolbar.
      </div>
      <div className="flex flex-col gap-2">
        {templates.length === 0 ? (
          <div className="rounded-lg border border-dashed border-border p-3 text-xs text-desc">
            No templates configured. Add one below or click Reset Defaults to restore built-in templates.
          </div>
        ) : (
          templates.map((tpl) => (
            <div
              key={tpl.id}
              className="flex items-start justify-between gap-2 rounded-lg border border-border p-3"
            >
              <div className="min-w-0 flex-1">
                <div className="text-sm font-medium">{tpl.title}</div>
                <pre className="mt-1 whitespace-pre-wrap text-xs text-desc font-mono line-clamp-3">
                  {tpl.body}
                </pre>
              </div>
              <Button
                size="sm"
                color="danger"
                variant="light"
                isDisabled={saving}
                onPress={() => void removeTemplate(tpl.id)}
              >
                Remove
              </Button>
            </div>
          ))
        )}
      </div>

      <div className="flex flex-col gap-2 rounded-lg border border-border p-3">
        <div className="flex items-center justify-between">
          <div className="text-sm font-medium">Add Template</div>
          <span className="text-xs text-desc">
            {templates.length} / {MAX_TEMPLATES}
          </span>
        </div>
        {atLimit && (
          <div className="text-xs text-warning">
            Maximum of {MAX_TEMPLATES} templates reached. Remove an existing template before adding another.
          </div>
        )}
        <Input
          size="sm"
          variant="bordered"
          label="Title"
          placeholder="e.g. Weekly Review"
          isDisabled={atLimit}
          value={title}
          onValueChange={setTitle}
        />
        <Textarea
          size="sm"
          variant="bordered"
          label="Markdown Body"
          placeholder="## Weekly Review — {{date}}"
          minRows={3}
          isDisabled={atLimit}
          value={body}
          onValueChange={setBody}
        />
        <div className="flex justify-end gap-2">
          <Button
            size="sm"
            variant="flat"
            isDisabled={saving}
            onPress={() => void saveAll([...DEFAULT_TEMPLATES])}
          >
            Reset Defaults
          </Button>
          <Button
            size="sm"
            color="primary"
            isLoading={saving}
            isDisabled={atLimit || !title.trim() || !body.trim()}
            onPress={() => void addTemplate()}
          >
            Add Template
          </Button>
        </div>
      </div>
    </div>
  );
}

export const noteTemplatesPlugin: BlinkoPluginDefinition = {
  manifest: {
    id: 'blinko.note-templates',
    name: 'Quick Note Templates',
    version: '1.0.0',
    description: 'Adds a toolbar picker to insert reusable Markdown templates with {{date}} / {{time}} variables.',
    author: 'Blinko',
    icon: 'tabler:template',
    permissions: ['ui:toolbar', 'editor:write', 'storage:plugin'],
    defaultEnabled: true,
    hasSettings: true,
  },

  async activate(ctx) {
    const state = getTemplatesState(ctx);
    ctx.onDispose(() => {
      templatesByContext.delete(ctx);
    });

    try {
      const saved = await ctx.storage.get(TEMPLATES_KEY);
      state.templates = parseTemplates(saved);
    } catch {
      state.templates = [...DEFAULT_TEMPLATES];
    }

    const toolbarName = 'blinko.note-templates:picker';
    ctx.ui.addToolbarIcon({
      name: toolbarName,
      icon: 'tabler:template',
      tooltip: 'Insert Note Template',
      placement: 'top',
      maxWidth: 280,
      content: () => {
        const container = document.createElement('div');
        container.className = 'flex flex-col gap-1 p-2 min-w-[220px]';

        const heading = document.createElement('div');
        heading.className = 'text-xs font-semibold text-desc px-2 py-1';
        heading.textContent = 'Insert Template';
        container.appendChild(heading);

        if (state.templates.length === 0) {
          const empty = document.createElement('div');
          empty.className = 'text-xs text-desc px-2 py-1.5';
          empty.textContent = 'No templates configured';
          container.appendChild(empty);
          return container;
        }

        for (const tpl of state.templates) {
          const btn = document.createElement('button');
          btn.type = 'button';
          btn.className =
            'w-full text-left px-2 py-1.5 rounded-md text-sm hover:bg-hover transition-colors cursor-pointer';
          btn.textContent = tpl.title;
          btn.addEventListener('click', () => {
            const rendered = renderTemplateVariables(tpl.body);
            if (ctx.editor.insertText(rendered)) {
              ctx.ui.closeToolbarContent(toolbarName);
            } else {
              ctx.ui.toastError('Open the note editor to insert a template');
            }
          });
          container.appendChild(btn);
        }

        return container;
      },
    });
  },

  renderSettings(ctx) {
    return <NoteTemplatesSettingsPanel ctx={ctx} />;
  },
};
